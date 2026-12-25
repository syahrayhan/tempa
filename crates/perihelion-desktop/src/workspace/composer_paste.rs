//! What T3 Code does with too much text: a large paste becomes a text file, and
//! a message over the length limit is not sent.

use super::*;

/// The longest message, counted as JavaScript counts a string.
const MESSAGE_LIMIT: usize = 120_000;
/// A paste of this many bytes or more is attached as a file.
const LARGE_PASTE: usize = 32 * 1024;

#[derive(Default)]
pub(super) struct PasteState {
    /// Files still being written or resized, per chat. A message waits for them.
    pub(super) attaching: HashMap<ThreadId, usize>,
    /// The last send was refused for its length.
    too_long: bool,
}

fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// How long the message `draft` would send is, its quote included.
fn message_length(draft: &ComposerDraft) -> usize {
    let quote = draft
        .reply
        .as_ref()
        .map_or(0, |r| length(&r.source.excerpt));
    length(draft.prompt().trim()) + quote
}

fn too_long_message(length: usize) -> Option<String> {
    let excess = length.checked_sub(MESSAGE_LIMIT).filter(|n| *n > 0)?;
    let characters = if excess == 1 {
        "character"
    } else {
        "characters"
    };
    Some(format!(
        "Prompt is {excess} {characters} over the 120,000-character limit. Shorten or split it \
         before sending."
    ))
}

/// Whether pasting `pasted` over `selected` units of a message of `typed` units
/// makes it an attachment.
fn attaches(pasted: &str, typed: usize, selected: usize) -> bool {
    pasted.len() >= LARGE_PASTE || typed.saturating_sub(selected) + length(pasted) > MESSAGE_LIMIT
}

/// Why a paste that would be a file went nowhere, and what else there is.
fn full_notice(inline: bool) -> String {
    let key = if cfg!(target_os = "macos") {
        "Cmd+Shift+V"
    } else {
        "Ctrl+Shift+V"
    };
    let full = composer_limits::TOO_MANY;
    match inline {
        true => format!("{full} Press {key} to paste this as text."),
        false => format!("{full} This paste is also too long to send as text."),
    }
}

/// Refuses text past the limit that was not typed in the composer.
impl Workspace {
    pub(super) fn refuses_long_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(why) = too_long_message(length(text.trim())) else {
            return false;
        };
        self.notice = Some(why.into());
        cx.notify();
        true
    }
}

/// `pasted-text.txt`, or the next number that no attached file has.
fn pasted_text_name(taken: &[String]) -> String {
    let taken: Vec<String> = taken
        .iter()
        .filter_map(|file| {
            Some(
                std::path::Path::new(file)
                    .file_name()?
                    .to_string_lossy()
                    .to_lowercase(),
            )
        })
        .collect();
    std::iter::once("pasted-text.txt".to_owned())
        .chain((2..).map(|n| format!("pasted-text-{n}.txt")))
        .find(|name| !taken.contains(name))
        .unwrap_or_default()
}

/// Writes a paste in a folder of its own, so its name stays the short one.
fn write_paste(name: &str, text: &str) -> std::io::Result<PathBuf> {
    let dir = crate::attachment_preview::pasted_root().join(ItemId::generate().to_string());
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    std::fs::write(&path, text)?;
    Ok(path)
}

impl Workspace {
    /// Says so and keeps the message when files are still on their way.
    pub(super) fn still_attaching(&mut self, cx: &mut Context<Self>) -> bool {
        let waiting = self
            .open
            .as_ref()
            .is_some_and(|open| self.paste.attaching.contains_key(&open.thread.id));
        if waiting {
            self.notice = Some("Still adding the attachment. Send again in a moment.".into());
            cx.notify();
        }
        waiting
    }

    pub(super) fn refuses_long_message(
        &mut self,
        draft: &ComposerDraft,
        cx: &mut Context<Self>,
    ) -> bool {
        self.paste.too_long = message_length(draft) > MESSAGE_LIMIT;
        cx.notify();
        self.paste.too_long
    }

    /// Why the message was not sent, until it is short enough.
    pub(super) fn render_length_error(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.paste.too_long {
            return None;
        }
        let message = too_long_message(message_length(&self.current_draft(cx)))?;
        Some(
            div()
                .id("prompt-length")
                .role(gpui_kit::Role::Alert)
                .aria_label(message.clone())
                .px_3()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(message)
                .into_any_element(),
        )
    }

    /// Attaches a large paste as a text file. False leaves it to be typed in.
    pub(super) fn paste_large_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(open) = &self.open else { return false };
        let composer = self.composer.read(cx);
        let typed = length(&composer.value());
        let selected = length(&composer.selected_value());
        if !attaches(text, typed, selected) {
            return false;
        }
        let waiting = self.paste.attaching.get(&open.thread.id);
        if self.attached_files.len() + waiting.copied().unwrap_or(0) >= composer_limits::MAX_FILES {
            let inline = typed.saturating_sub(selected) + length(text) <= MESSAGE_LIMIT;
            self.notice = Some(full_notice(inline).into());
            cx.notify();
            return true;
        }
        let thread = open.thread.id.clone();
        let workdir = open.workdir.clone();
        let name = pasted_text_name(&self.attached_files);
        let text = text.to_owned();
        *self.paste.attaching.entry(thread.clone()).or_default() += 1;
        let window = self.window_handle;
        cx.spawn(async move |this, cx| {
            let (text, written) = cx
                .background_spawn(async move {
                    let written = write_paste(&name, &text);
                    (text, written)
                })
                .await;
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.attached(&thread);
                    match written {
                        Ok(path) => this.attach_to_draft(&thread, &[path], &workdir, true, cx),
                        // The words are not lost: they go where they were aimed.
                        Err(error) => {
                            this.fail("Couldn't attach the paste", error);
                            if this.open.as_ref().is_some_and(|o| o.thread.id == thread) {
                                this.composer
                                    .update(cx, |state, cx| state.replace(text, window, cx));
                            } else {
                                this.drafts.entry(thread).or_default().text.push_str(&text);
                            }
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        true
    }

    /// One of the files a chat waited for has arrived, or failed.
    pub(super) fn attached(&mut self, thread: &ThreadId) {
        if let Some(waiting) = self.paste.attaching.get_mut(thread) {
            *waiting -= 1;
            if *waiting == 0 {
                self.paste.attaching.remove(thread);
            }
        }
    }

    /// Mod+Shift+V: the clipboard goes into the message however large it is.
    pub(super) fn paste_inline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.read(cx).is_composing() {
            return;
        }
        // The menu's "Paste as Text" also comes here with the cursor in another field.
        if !self.composer.focus_handle(cx).contains_focused(window, cx) {
            cx.propagate();
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            cx.propagate();
            return;
        };
        self.composer
            .update(cx, |state, cx| state.replace(text, window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{ClipboardItem, TestAppContext, test::TestWindowExt as _};

    #[test]
    fn large_pastes_and_long_messages_are_told_apart() {
        assert!(!attaches("small", 0, 0));
        assert!(attaches(&"x".repeat(LARGE_PASTE), 0, 0));
        // Bytes, not characters, make a paste large.
        assert!(attaches(&"é".repeat(LARGE_PASTE / 2), 0, 0));
        assert!(attaches("12", MESSAGE_LIMIT - 1, 0));
        assert!(!attaches("12", MESSAGE_LIMIT, 2));
        assert_eq!(too_long_message(MESSAGE_LIMIT), None);
        assert!(
            too_long_message(MESSAGE_LIMIT + 1)
                .is_some_and(|m| m.starts_with("Prompt is 1 character over"))
        );
        let taken = ["/tmp/a/pasted-text.txt".to_owned()];
        assert!(full_notice(true).contains("Shift+V to paste this as text"));
        assert!(!full_notice(false).contains("Shift+V"));
        assert_eq!(pasted_text_name(&[]), "pasted-text.txt");
        assert_eq!(pasted_text_name(&taken), "pasted-text-2.txt");
    }

    #[gpui_kit::test]
    fn a_large_paste_is_attached_and_a_long_message_stays(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        let large = "x".repeat(LARGE_PASTE);
        let paste = |key: String, cx: &mut TestAppContext| {
            cx.write_to_clipboard(ClipboardItem::new_string(large.clone()));
            cx.update_window(window, |_, w, app| {
                owner.update(app, |view, cx| {
                    view.composer.update(cx, |input, cx| input.focus(w, cx));
                });
                w.render_frame(app);
                w.press(&key, app);
                w.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
        })
        .unwrap();
        paste(format!("{main}-v"), cx);
        cx.update(|app| {
            let view = owner.read(app);
            assert_eq!(view.composer.read(app).value(), "");
            let file = std::path::Path::new(&view.attached_files[0]);
            assert_eq!(file.file_name().unwrap(), "pasted-text.txt");
            assert_eq!(std::fs::read_to_string(file).unwrap().len(), LARGE_PASTE);
        });
        paste(format!("{main}-shift-v"), cx);
        cx.update(|app| {
            assert_eq!(
                owner.read(app).composer.read(app).value().len(),
                LARGE_PASTE
            )
        });

        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                let long = "y".repeat(MESSAGE_LIMIT + 1);
                view.composer
                    .update(cx, |input, cx| input.set_value(long, w, cx));
                assert!(!view.send(w, cx));
                assert!(view.paste.too_long);
                assert_eq!(view.composer.read(cx).value().len(), MESSAGE_LIMIT + 1);
                assert!(view.render_length_error(cx).is_some());

                // A hundred files: the paste is not silently left out.
                view.composer
                    .update(cx, |input, cx| input.set_value("", w, cx));
                view.attached_files = (0..100).map(|n| format!("{n}.txt")).collect();
                assert!(view.paste_large_text(&"x".repeat(LARGE_PASTE), cx));
                assert!(view.notice.as_ref().unwrap().contains("Shift+V"));
                assert_eq!(view.attached_files.len(), 100);

                // Typed elsewhere than the composer, the limit holds too.
                let long = "y".repeat(MESSAGE_LIMIT + 1);
                view.notice = None;
                assert!(!view.ask_side_question(long.clone(), cx));
                assert!(view.notice.as_ref().unwrap().contains("over the 120,000"));
                // Sent from the composer, it stays there with its lines.
                view.attached_files.clear();
                let lines = format!("/btw if x:\n\treturn 1\n{long}");
                view.composer
                    .update(cx, |input, cx| input.set_value(lines.clone(), w, cx));
                view.submit(w, cx);
                assert!(view.composer.read(cx).value() == lines);
                assert!(view.side_chat_input.read(cx).value().is_empty());
                view.compare_input
                    .update(cx, |input, cx| input.set_value(long, w, cx));
                view.notice = None;
                view.run_comparison_from_input(w, cx);
                assert!(view.notice.as_ref().unwrap().contains("over the 120,000"));
            });
        })
        .unwrap();
    }
}

//! API keys pasted into the composer, as T3 Code holds them: chips above the
//! message instead of the key in it. "Secure key" writes each to a private
//! file and puts its path in the message. The values are kept in memory only,
//! so no draft, history or database ever holds one.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::{PastedKey, key_name_problem, pasted_key_reference, pasted_keys};

#[derive(Default)]
pub(super) struct KeyChips {
    chats: HashMap<ThreadId, Vec<Chip>>,
    next: u64,
    open: Option<OpenChip>,
    saving: bool,
}

struct Chip {
    id: u64,
    key: PastedKey,
}

/// The chip whose details show.
struct OpenChip {
    id: u64,
    name: Entity<InputState>,
    revealed: bool,
    confirming: bool,
}

fn last_four(value: &str) -> String {
    let skip = value.chars().count().saturating_sub(4);
    value.chars().skip(skip).collect()
}

impl Workspace {
    /// Takes the keys out of a paste into the composer. False leaves the paste
    /// to the composer.
    pub(super) fn paste_secret_keys(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return false;
        };
        let Some((keys, rest)) = pasted_keys(text) else {
            return false;
        };
        // One key, nothing else, and an agent asking: it fills the card, and
        // the user still chooses to save it.
        if keys.len() == 1
            && rest.is_empty()
            && self.fill_secret_card(&thread, &keys[0].value, window, cx)
        {
            return true;
        }
        for key in keys {
            self.key_chips.next += 1;
            let id = self.key_chips.next;
            let chips = self.key_chips.chats.entry(thread.clone()).or_default();
            chips.push(Chip { id, key });
        }
        if !rest.is_empty() {
            let composer = self.composer.clone();
            // The composer is still handling the paste.
            window.defer(cx, move |window, cx| {
                composer.update(cx, |state, cx| state.replace(rest, window, cx));
            });
        }
        cx.notify();
        true
    }

    fn chips(&self) -> &[Chip] {
        self.open
            .as_ref()
            .and_then(|open| self.key_chips.chats.get(&open.thread.id))
            .map_or(&[], Vec::as_slice)
    }

    fn drop_key(&mut self, thread: &ThreadId, id: u64, cx: &mut Context<Self>) {
        if let Some(chips) = self.key_chips.chats.get_mut(thread) {
            chips.retain(|chip| chip.id != id);
            if chips.is_empty() {
                self.key_chips.chats.remove(thread);
            }
        }
        if self.key_chips.open.as_ref().is_some_and(|o| o.id == id) {
            self.key_chips.open = None;
        }
        cx.notify();
    }

    fn show_key(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.key_chips.open.as_ref().is_some_and(|o| o.id == id) {
            self.key_chips.open = None;
        } else if let Some(chip) = self.chips().iter().find(|chip| chip.id == id) {
            let name = chip.key.name.clone();
            let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
            self.key_chips.open = Some(OpenChip {
                id,
                name,
                revealed: false,
                confirming: false,
            });
        }
        cx.notify();
    }

    fn rename_key(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let Some(details) = self.key_chips.open.as_ref().filter(|o| o.id == id) else {
            return;
        };
        let name = details.name.read(cx).value().trim().to_owned();
        let Some(chips) = self.key_chips.chats.get_mut(&open.thread.id) else {
            return;
        };
        let taken: Vec<&str> = chips
            .iter()
            .filter(|chip| chip.id != id)
            .map(|chip| chip.key.name.as_str())
            .collect();
        if let Some(why) = key_name_problem(&name, &taken) {
            self.notice = Some(why.into());
        } else if let Some(chip) = chips.iter_mut().find(|chip| chip.id == id) {
            chip.key.name = name;
        }
        cx.notify();
    }

    /// The full key goes into the message, after the user said so.
    fn paste_key_as_is(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let Some(line) = self
            .chips()
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.key.line.clone())
        else {
            return;
        };
        self.drop_key(&thread, id, cx);
        self.add_to_composer(&line, window, cx);
        self.schedule_composer_draft_save(cx);
    }

    /// Writes each key to a private file and puts the paths in the message.
    fn secure_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        if self.key_chips.saving {
            return;
        }
        let pending: Vec<(u64, PastedKey)> = self
            .chips()
            .iter()
            .map(|chip| (chip.id, chip.key.clone()))
            .collect();
        self.key_chips.saving = true;
        let engine = self.engine.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    pending
                        .into_iter()
                        .map(|(id, key)| {
                            let file = engine.write_secret_file(&key.value)?;
                            Ok((id, pasted_key_reference(&key.name, &file)))
                        })
                        .collect::<Vec<perihelion_engine::Result<(u64, String)>>>()
                })
                .await;
            let _ = window_handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.key_chips.saving = false;
                    let mut references = Vec::new();
                    for one in saved {
                        match one {
                            Ok((id, reference)) => {
                                this.drop_key(&thread, id, cx);
                                references.push(reference);
                            }
                            Err(error) => this.fail("Couldn't secure all keys", error),
                        }
                    }
                    if !references.is_empty() {
                        this.add_references(&thread, references.join(" "), window, cx);
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    fn add_references(
        &mut self,
        thread: &ThreadId,
        references: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let joined = |text: &str| match text.trim_end() {
            "" => format!("{references} "),
            text => format!("{text} {references} "),
        };
        // The chat may have been left while the files were written.
        if self.open.as_ref().is_some_and(|o| o.thread.id == *thread) {
            let text = joined(&self.composer.read(cx).value());
            self.write_draft_text(text, window, cx);
            self.schedule_composer_draft_save(cx);
        } else {
            let draft = self.drafts.entry(thread.clone()).or_default();
            draft.text = joined(&draft.text);
        }
    }

    /// The chips above the message and the button that secures them.
    pub(super) fn render_key_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let chips = self.chips();
        if chips.is_empty() {
            return None;
        }
        let palette = theme::palette(cx);
        let duplicate = |ix: usize| chips[..ix].iter().any(|c| c.key.name == chips[ix].key.name);
        let any_duplicate = (0..chips.len()).any(duplicate);
        let mut buttons = Vec::new();
        for (ix, chip) in chips.iter().enumerate() {
            let id = chip.id;
            let button = Button::new(("secret-key", id))
                .outline()
                .xsmall()
                .icon(if duplicate(ix) {
                    IconName::TriangleAlert
                } else {
                    IconName::KeyRound
                })
                .label(chip.key.name.clone())
                .on_click(cx.listener(move |this, _, window, cx| this.show_key(id, window, cx)));
            buttons.push(button);
        }
        let secure = Button::new("secret-key-secure")
            .primary()
            .xsmall()
            .label(match chips.len() {
                1 => "Secure key".to_owned(),
                count => format!("Secure all ({count})"),
            })
            .disabled(any_duplicate || self.key_chips.saving)
            .on_click(cx.listener(|this, _, window, cx| this.secure_keys(window, cx)));
        let details = self.key_chips.open.as_ref().and_then(|open| {
            let ix = chips.iter().position(|chip| chip.id == open.id)?;
            Some(self.render_key_details(&chips[ix], open, duplicate(ix), cx))
        });
        Some(
            v_flex()
                .id("secret-keys")
                .test_support()
                .gap_1p5()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1p5()
                        .children(buttons)
                        .child(secure),
                )
                .children(details)
                .text_color(palette.text_secondary)
                .into_any_element(),
        )
    }

    fn render_key_details(
        &self,
        chip: &Chip,
        open: &OpenChip,
        duplicate: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let id = chip.id;
        let card = v_flex()
            .gap_2()
            .p_2()
            .text_xs()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(palette.outline);
        if open.confirming {
            return card
                .child("The full key will appear in your draft and chat history if you send it.")
                .child(
                    h_flex()
                        .justify_end()
                        .gap_1()
                        .child(
                            Button::new("secret-key-cancel")
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(open) = &mut this.key_chips.open {
                                        open.confirming = false;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("secret-key-plain")
                                .danger()
                                .xsmall()
                                .label("Paste as is")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.paste_key_as_is(id, window, cx)
                                })),
                        ),
                )
                .into_any_element();
        }
        let shown = if open.revealed {
            chip.key.value.clone()
        } else {
            format!("•••• •••• {}", last_four(&chip.key.value))
        };
        card.child(
            h_flex()
                .gap_1()
                .child(Input::new(&open.name).xsmall().aria_label("Key name"))
                .child(
                    Button::new("secret-key-rename")
                        .xsmall()
                        .label("Rename")
                        .on_click(cx.listener(move |this, _, _, cx| this.rename_key(id, cx))),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(shown),
                )
                .child(
                    Button::new("secret-key-show")
                        .ghost()
                        .xsmall()
                        .icon(if open.revealed {
                            IconName::EyeOff
                        } else {
                            IconName::Eye
                        })
                        .accessibility_label(format!("Show {}", chip.key.name))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(open) = &mut this.key_chips.open {
                                open.revealed = !open.revealed;
                            }
                            cx.notify();
                        })),
                ),
        )
        .when(duplicate, |card| {
            card.child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_color(palette.warning)
                            .child("Duplicate key name"),
                    )
                    .child(
                        Button::new("secret-key-replace")
                            .outline()
                            .xsmall()
                            .label("Replace existing")
                            .on_click(cx.listener(move |this, _, _, cx| this.replace_key(id, cx))),
                    ),
            )
        })
        .child("Kept out of chat, in a private file this agent's commands can read for 24 hours")
        .child(
            h_flex()
                .justify_between()
                .child(
                    Button::new("secret-key-remove")
                        .ghost()
                        .xsmall()
                        .label("Remove")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(thread) =
                                this.open.as_ref().map(|open| open.thread.id.clone())
                            {
                                this.drop_key(&thread, id, cx);
                            }
                        })),
                )
                .child(
                    Button::new("secret-key-as-is")
                        .outline()
                        .xsmall()
                        .label("Paste as is")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(open) = &mut this.key_chips.open {
                                open.confirming = true;
                            }
                            cx.notify();
                        })),
                ),
        )
        .into_any_element()
    }

    /// This duplicate takes the place of the earlier key of its name.
    fn replace_key(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let chips = self.chips();
        let Some(name) = chips
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.key.name.clone())
        else {
            return;
        };
        let earlier = chips
            .iter()
            .find(|c| c.id != id && c.key.name == name)
            .map(|c| c.id);
        if let Some(earlier) = earlier {
            self.drop_key(&thread, earlier, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::TestAppContext;

    /// A made-up key with the marks of a real one.
    fn key() -> String {
        format!("ghp_{}", "aZQ7".repeat(9))
    }

    #[gpui_kit::test]
    fn a_pasted_key_stays_out_of_the_message_until_it_is_a_file(cx: &mut TestAppContext) {
        let (owner, window, _ids, dirs) = window_with_chats(cx, &["One"]);
        cx.executor().allow_parking();
        let value = key();
        let pasted = format!("please use\n{value}\n");
        cx.update_window(window, |_, window, cx| {
            owner.update(cx, |this, cx| {
                assert!(!this.paste_secret_keys("plain words", window, cx));
                assert!(this.paste_secret_keys(&pasted, window, cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            owner.update(cx, |this, cx| {
                let text = this.composer.read(cx).value().to_string();
                assert!(
                    text.contains("please use") && !text.contains(&value),
                    "{text}"
                );
                assert_eq!(this.chips()[0].key.name, "GITHUB_TOKEN");
                this.secure_keys(window, cx);
            });
        })
        .unwrap();
        for _ in 0..600 {
            cx.run_until_parked();
            if cx.update(|cx| owner.read(cx).chips().is_empty()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let text = cx.update(|cx| owner.read(cx).composer.read(cx).value().to_string());
        assert!(text.contains("GITHUB_TOKEN (saved in `"), "{text}");
        assert!(!text.contains(&value));
        let file = text.split('`').nth(1).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), value);
        drop(dirs);
    }
}

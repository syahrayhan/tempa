//! Shared editable working copy used by Files and Review. A pending save belongs to this
//! entity, not the selection of the view that happened to start it.
mod dialog;
mod disk;
mod recovery;
mod registry;
pub(crate) use dialog::notice_button;
pub(crate) use disk::{Document, FileKey};
pub(crate) use recovery::{Recovery, init as init_recovery};
pub(crate) use registry::{save_pending, unsaved_below};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::motion::Button;

/// How long typing has to stop before the file is saved.
const AUTOSAVE_DELAY: Duration = Duration::from_millis(500);

pub(crate) enum EditEvent {
    Changed,
    /// It holds the file's new text; nobody typed.
    Renewed,
    Status,
    Saved,
}

pub(crate) struct WorkingCopy {
    pub input: Entity<EditorState>,
    pub dirty: bool,
    pub saving: bool,
    pub error: Option<SharedString>,
    /// The file changed on disk under unsaved edits; both texts stay until the user picks one.
    pub conflict: bool,
    /// What the file held when the conflict was raised: all that Save may replace.
    seen: Option<String>,
    /// It changed once more while the conflict was showing.
    changed_again: bool,
    /// The user threw the edits away, so closing must not save them.
    discarded: bool,
    /// Text kept from an earlier session or a failed save, waiting to be taken back.
    recovered: Option<(PathBuf, String)>,
    /// The recovery file whose text is in the editor now; removed once a save succeeds.
    restored: Option<PathBuf>,
    file: Document,
    disk: String,
    clean: String,
    /// The text a save in flight is writing.
    writing: Option<String>,
    _autosave: Task<()>,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<EditEvent> for WorkingCopy {}

/// The unsaved text of a closing editor.
struct Unsaved {
    file: Document,
    /// What the file may hold for the write to be safe; `None` when it must not be written.
    expected: Option<Vec<String>>,
    text: String,
}

/// Keeps the text in a recovery file, which replaces the one it was restored from.
fn keep_instead(unsaved: &Unsaved, restored: Option<PathBuf>, cx: &mut App) {
    let kept = recovery::keep(&unsaved.file.key, &unsaved.text, cx);
    if kept.is_some() && kept != restored {
        recovery::remove(restored.as_deref());
    }
}

impl Unsaved {
    fn write(&self) -> Result<(), String> {
        let Some(expected) = &self.expected else {
            return Err(self.file.changed_message());
        };
        let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
        self.file.replace(&expected, &self.text)
    }
}

pub(crate) fn editor_state<T: 'static>(
    path: &str,
    text: String,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<EditorState> {
    // A file without an extension, like `Makefile`, is known by its name.
    let path = Path::new(path);
    let language = match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => ext.to_lowercase(),
        None => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "text".into()),
    };
    cx.new(|cx| {
        let mut editor = EditorState::new(window, cx)
            .language(language)
            .soft_wrap(crate::theme::code_wrap())
            .line_number(true)
            .default_value(text);
        editor.set_highlighter_factory(crate::code_colors::editor_factory(), cx);
        editor
    })
}

/// Where the byte `at` of `before` is in `after`: behind the same words, or else in the
/// line that is the same, or else in the line with the same number.
fn carried(before: &str, after: &str, at: usize) -> usize {
    let same = |pairs: &mut dyn Iterator<Item = (u8, u8)>| {
        pairs.take_while(|(old, new)| old == new).count()
    };
    if at <= same(&mut before.bytes().zip(after.bytes())) {
        return at;
    }
    let line = before[..at].rfind('\n').map_or(0, |ix| ix + 1);
    if before.len() - line <= same(&mut before.bytes().rev().zip(after.bytes().rev())) {
        return after.len() - (before.len() - at);
    }
    let (old, new): (Vec<_>, Vec<_>) = (before.split('\n').collect(), after.split('\n').collect());
    let row = before[..at].matches('\n').count();
    // Of lines with the same words, the one between the same lines.
    let beside = |ix: usize| {
        let above = ix > 0 && row > 0 && new[ix - 1] == old[row - 1];
        let below = new
            .get(ix + 1)
            .is_some_and(|next| old.get(row + 1) == Some(next));
        usize::from(above) + usize::from(below)
    };
    let found = (0..new.len())
        .filter(|ix| new[*ix] == old[row])
        .max_by_key(|ix| (beside(*ix), std::cmp::Reverse(ix.abs_diff(row))))
        .unwrap_or(row.min(new.len() - 1));
    let above: usize = new[..found].iter().map(|line| line.len() + 1).sum();
    // The input moves a caret off the middle of a character.
    above + (at - line).min(new[found].len())
}

impl WorkingCopy {
    /// Whether `text` is what this copy last read from or wrote to the file.
    pub fn is(&self, text: &str) -> bool {
        self.disk == text
    }

    pub fn new(file: Document, disk: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = editor_state(&file.key.path, disk.clone(), window, cx);
        let clean = input.read(cx).text().to_string();
        let subscriptions = vec![
            cx.subscribe(&input, |this, input, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.dirty = input.read(cx).text() != this.clean.as_str();
                    // `error` stays until a save succeeds: the text is still not on disk.
                    this.schedule_save(cx);
                    cx.emit(EditEvent::Changed);
                    cx.notify();
                }
                InputEvent::Blur => this.save(cx),
                _ => {}
            }),
            cx.on_release(|this, cx| {
                // With no window left the app is on its way out, and background work
                // would be lost with it.
                if cx.windows().is_empty() {
                    this.save_now_or_keep(cx);
                } else {
                    this.flush(cx).detach();
                }
            }),
            // Written on the spot: quitting does not wait for background work.
            cx.on_app_quit(|this, cx| {
                this.save_now_or_keep(cx);
                std::future::ready(())
            }),
        ];
        input.update(cx, |s, cx| s.focus(window, cx));
        registry::register(&file.key, cx);
        if let Some(dir) = recovery::dir(cx) {
            let (key, disk) = (file.key.clone(), disk.clone());
            cx.spawn(async move |this, cx| {
                let found = cx
                    .background_spawn(async move { recovery::find(&dir, &key, &disk) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.recovered = found;
                    cx.notify();
                });
            })
            .detach();
        }
        Self {
            recovered: None,
            restored: None,
            input,
            file,
            disk,
            clean,
            dirty: false,
            saving: false,
            error: None,
            conflict: false,
            seen: None,
            changed_again: false,
            discarded: false,
            writing: None,
            _autosave: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self._autosave = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.save(cx));
        });
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        if !self.dirty || self.saving || self.conflict {
            return;
        }
        self.write(false, cx);
    }

    /// The user keeps their text, over the change that raised the conflict.
    fn save_over(&mut self, cx: &mut Context<Self>) {
        if !self.saving {
            self.write(true, cx);
        }
    }

    fn write(&mut self, over: bool, cx: &mut Context<Self>) {
        self.saving = true;
        let file = self.file.clone();
        let expected = match &self.seen {
            Some(seen) if over => seen.clone(),
            _ => self.disk.clone(),
        };
        let text = self.input.read(cx).text().to_string();
        self.writing = Some(text.clone());
        cx.spawn(async move |this, cx| {
            let (result, seen, text, file) = cx
                .background_spawn(async move {
                    let result = file.write(&expected, &text);
                    let conflicted = result
                        .as_ref()
                        .is_err_and(|error| *error == file.changed_message());
                    let seen = conflicted.then(|| file.text().ok()).flatten();
                    (result, seen, text, file)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                this.writing = None;
                match result {
                    Ok(()) => {
                        this.conflict = false;
                        this.seen = None;
                        this.changed_again = false;
                        this.error = None;
                        this.saved_to_disk();
                        this.disk = text.clone();
                        this.clean = text;
                        this.dirty = this.input.read(cx).text() != this.clean.as_str();
                        // Typed while the save ran.
                        if this.dirty {
                            this.schedule_save(cx);
                        }
                        cx.emit(EditEvent::Saved);
                    }
                    Err(e) => {
                        this.changed_again = this.conflict;
                        this.seen = seen;
                        this.conflict = e == file.changed_message();
                        this.error = (!this.conflict).then(|| e.into());
                        cx.emit(EditEvent::Status);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.emit(EditEvent::Status);
        cx.notify();
    }

    /// What closing has to write: the file, what it may hold, and the text. `None` when
    /// nothing is unsaved.
    fn unsaved(&self, cx: &App) -> Option<Unsaved> {
        if !self.dirty || self.discarded {
            return None;
        }
        let text = self.input.read(cx).text().to_string();
        // A save still in flight may or may not have landed yet.
        let mut expected = vec![self.disk.clone(), text.clone()];
        expected.extend(self.writing.clone());
        Some(Unsaved {
            file: self.file.clone(),
            expected: (!self.conflict).then_some(expected),
            text,
        })
    }

    /// Writes what is still unsaved when the editor closes. Text that cannot go into the
    /// file is kept in a recovery file and the user is told.
    fn flush(&mut self, cx: &mut App) -> Task<()> {
        let Some(unsaved) = self.unsaved(cx) else {
            return Task::ready(());
        };
        let write = cx
            .background_executor()
            .spawn(async move { (unsaved.write().is_ok(), unsaved) });
        let restored = self.restored.take();
        cx.spawn(async move |cx| match write.await {
            (true, _) => recovery::remove(restored.as_deref()),
            (false, unsaved) => cx.update(|cx| keep_instead(&unsaved, restored, cx)),
        })
    }

    /// [`Self::flush`] on this thread, for when the app is quitting.
    fn save_now_or_keep(&mut self, cx: &mut App) {
        let Some(unsaved) = self.unsaved(cx) else {
            return;
        };
        if unsaved.write().is_err() {
            keep_instead(&unsaved, self.restored.take(), cx);
        } else {
            self.saved_to_disk();
            // The release that follows must not write again.
            self.dirty = false;
        }
    }

    fn saved_to_disk(&mut self) {
        recovery::remove(self.restored.take().as_deref());
    }

    /// Puts the kept text back into the editor. It is not saved on its own: the file may
    /// have moved on, so the user picks Save or the file's version.
    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A save in flight would clear the conflict, then save the restored text over the
        // file without asking.
        if self.saving || self.recovered.is_none() {
            return;
        }
        if self.dirty {
            let current = self.input.read(cx).text().to_string();
            // Without a copy of what is in the editor, it stays there.
            if recovery::keep(&self.file.key, &current, cx).is_none() {
                return;
            }
        }
        let Some((entry, text)) = self.recovered.take() else {
            return;
        };
        self._autosave = Task::ready(());
        self.seen = None;
        self.changed_again = false;
        self.restored = Some(entry);
        self.conflict = true;
        self.input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.dirty = self.input.read(cx).text() != self.clean.as_str();
        cx.emit(EditEvent::Changed);
        cx.notify();
    }

    fn drop_recovered(&mut self, cx: &mut Context<Self>) {
        if let Some((entry, _)) = self.recovered.take() {
            recovery::remove(Some(&entry));
        }
        cx.notify();
    }

    fn render_recovered(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("file-recovered-text")
            .test_support()
            .flex_none()
            .flex_wrap()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(
                div()
                    .flex_1()
                    // In a narrow pane the buttons move below, not the words.
                    .min_w(gpui_kit::px(200.))
                    .text_color(cx.theme().muted_foreground)
                    .child("Perihelion kept text of this file that it could not save."),
            )
            .child(
                Button::new("file-recovered-restore")
                    .outline()
                    .xsmall()
                    .label("Restore it")
                    .disabled(self.saving)
                    .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
            )
            .child(
                Button::new("file-recovered-drop")
                    .outline()
                    .xsmall()
                    .label("Delete it")
                    .on_click(cx.listener(|this, _, _, cx| this.drop_recovered(cx))),
            )
    }

    /// Marks the edits thrown away, so closing the editor leaves the file alone.
    pub fn discard(&mut self) {
        self.discarded = true;
        self.saved_to_disk();
        self._autosave = Task::ready(());
    }

    /// Holds `text` of `file` from here on. The input stays the same one, so what has the
    /// keyboard keeps it, its find field too, and typing goes on at the same words.
    pub fn take(
        &mut self,
        file: Document,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file = file;
        self.disk = text.clone();
        self.clean = self.input.update(cx, |input, cx| {
            let before = input.text().to_string();
            let (selections, scroll) = (input.selections(), input.scroll_offset());
            let line = input.cursor_position().line;
            input.set_value(text, window, cx);
            let after = input.text().to_string();
            let at = |place| carried(&before, &after, place);
            let selections = (selections.into_iter())
                .map(|(range, reversed)| (at(range.start)..at(range.end), reversed))
                .collect();
            input.set_selections(selections, cx);
            // The caret stays where it is on screen.
            let moved = input.cursor_position().line as f32 - line as f32;
            let height = input.line_height().unwrap_or_default();
            input.set_scroll_offset(
                scroll - gpui_kit::point(gpui_kit::px(0.), height * moved),
                cx,
            );
            after
        });
        self.dirty = false;
        self.conflict = false;
        self.seen = None;
        self.changed_again = false;
        self.error = None;
        cx.emit(EditEvent::Renewed);
        cx.notify();
    }

    /// Takes the text on disk and drops the user's own.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.file.key.clone();
        self._autosave = Task::ready(());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { key.read() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((file, text)) => {
                        this.take(file, text, window, cx);
                        this.saved_to_disk();
                        cx.emit(EditEvent::Saved);
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_conflict(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("file-changed-on-disk")
            .test_support()
            .flex_none()
            .flex_wrap()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(
                div()
                    .flex_1()
                    // In a narrow pane the buttons move below, not the words.
                    .min_w(gpui_kit::px(200.))
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.changed_again {
                        "The file changed on disk again. Saving replaces the newest change."
                    } else {
                        "The file changed on disk while you were editing. \
                         Saving replaces that change."
                    }),
            )
            .child(
                Button::new("file-conflict-save")
                    .outline()
                    .xsmall()
                    .label("Save")
                    .disabled(self.saving)
                    .on_click(cx.listener(|this, _, _, cx| this.save_over(cx))),
            )
            .child(
                Button::new("file-conflict-load")
                    .outline()
                    .xsmall()
                    .label("Load the file and drop my changes")
                    .disabled(self.saving)
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            )
    }
}
impl Render for WorkingCopy {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("worktree-editor")
            .size_full()
            .min_w_0()
            .min_h_0()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let m = &event.keystroke.modifiers;
                if (if cfg!(target_os = "macos") {
                    m.platform
                } else {
                    m.control
                }) && event.keystroke.key.as_str() == "s"
                {
                    this.save(cx);
                    cx.stop_propagation();
                }
            }))
            .when(self.recovered.is_some(), |this| {
                this.child(self.render_recovered(cx))
            })
            .when(self.conflict, |this| this.child(self.render_conflict(cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.input).bordered(false).size_full()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext, base::Root, px, size};

    #[test]
    fn a_caret_is_carried_to_the_same_words() {
        // `|` is the caret, before and after.
        for (before, after) in [
            ("one|\ntwo\n", "one|\ntwo\nthree\n"),
            ("one\ntwo|\n", "zero\none\ntwo|\n"),
            ("one\ntwo|\n", "zero\none\ntwo|\nthree\n"),
            ("a\n}|\nb\n}\n", "}\nx\na\n}|\nb\n}\nc\n"),
            ("one\ntw|o\nend\n", "zero\nTW|O\n\nlast\n"),
            ("é\nfür| x\n", "ü\né\nfür| x\ny\n"),
            ("one\ntwo|", "|"),
            ("|one", "zero|"),
        ] {
            let at = before.find('|').unwrap();
            let want = after.find('|').unwrap();
            let (before, after) = (before.replace('|', ""), after.replace('|', ""));
            if at > 0 {
                assert_eq!(carried(&before, &after, at), want, "{before:?} {after:?}");
            } else {
                assert_eq!(carried(&before, &after, 0), 0);
            }
        }
    }

    fn key(dir: &Path) -> FileKey {
        FileKey {
            root: dir.into(),
            path: "a.txt".into(),
        }
    }

    /// An editor of `dir/a.txt` with "typed " not written yet.
    fn typed_into(dir: &Path, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<WorkingCopy>) {
        cx.update(gpui_kit::init);
        let (file, text) = key(dir).read().unwrap();
        let mut view = None;
        let handle = cx.open_window(size(px(800.), px(600.)), |window, cx| {
            let copy = cx.new(|cx| WorkingCopy::new(file, text, window, cx));
            view = Some(copy.clone());
            Root::new(copy, window, cx)
        });
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            window.input("typed ", app);
        })
        .unwrap();
        (handle.into(), view.unwrap())
    }

    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "old").unwrap();
        dir
    }

    fn read(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("a.txt")).unwrap()
    }

    fn click(window: AnyWindowHandle, id: &'static str, cx: &mut TestAppContext) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click(id, app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn save_replaces_only_the_change_that_raised_the_conflict(cx: &mut TestAppContext) {
        let dir = folder();
        let (window, copy) = typed_into(dir.path(), cx);
        std::fs::write(dir.path().join("a.txt"), "theirs").unwrap();
        copy.update(cx, |copy, cx| copy.save(cx));
        cx.run_until_parked();
        std::fs::write(dir.path().join("a.txt"), "newer").unwrap();
        click(window, "file-conflict-save", cx);
        assert_eq!(read(dir.path()), "newer");
        copy.read_with(cx, |copy, _| assert!(copy.conflict && copy.changed_again));
        click(window, "file-conflict-save", cx);
        assert_eq!(read(dir.path()), "typed old");
        copy.read_with(cx, |copy, _| assert!(!copy.conflict));
    }

    #[gpui_kit::test]
    fn restore_waits_for_a_save_and_needs_a_copy_of_the_text(cx: &mut TestAppContext) {
        let dir = folder();
        let data = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            init_recovery(data.path().join("recovery"), cx);
            assert!(recovery::keep(&key(dir.path()), "kept", cx).is_some());
        });
        let (window, copy) = typed_into(dir.path(), cx);
        cx.update_window(window, |_, window, app| {
            copy.update(app, |copy, cx| {
                copy.save(cx);
                copy.restore(window, cx);
                assert!(copy.recovered.is_some(), "not while saving");
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(read(dir.path()), "typed old");

        // No copy can be kept: the folder's place is taken by a file.
        std::fs::write(data.path().join("blocked"), "").unwrap();
        cx.update(|cx| init_recovery(data.path().join("blocked"), cx));
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.input("more ", app);
        })
        .unwrap();
        cx.update_window(window, |_, window, app| {
            copy.update(app, |copy, cx| {
                copy.restore(window, cx);
                assert!(copy.recovered.is_some());
                assert_eq!(copy.input.read(cx).text().to_string(), "typed more old");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn closing_the_last_window_writes_before_it_returns(cx: &mut TestAppContext) {
        let dir = folder();
        let (window, copy) = typed_into(dir.path(), cx);
        drop(copy);
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        // Nothing has run in the background: the app may already be gone by then.
        assert_eq!(read(dir.path()), "typed old");
    }
}

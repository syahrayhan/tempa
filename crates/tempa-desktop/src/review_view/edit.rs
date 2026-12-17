//! Editing a changed file right in the review. "Edit" on the path bar swaps the diff for an
//! editor on the working copy, with the lines that differ from `HEAD` marked as you type; in
//! the split layout the `HEAD` version sits read-only beside it. Save writes the file and
//! reads the diff again.
//!
//! The edits stay in memory while another file is selected, so switching away and back keeps
//! them; they are dropped with "Discard edits" or when the review moves to another worktree.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::IconNamed as _;
use gpui_kit::component::input::{
    Editor, EditorState, LineDecoration, LineDecorationCollection, LineDecorationProvider,
};

use super::*;

/// Files larger than this are not opened in the editor.
const MAX_EDIT_BYTES: usize = 2 * 1024 * 1024;

/// A line diff stops looking for the best match past this many cells and marks the whole
/// changed middle instead, so typing in a large file stays quick.
const MAX_DIFF_CELLS: usize = 1_000_000;

/// The editor of one changed file.
pub(super) struct DiffEdit {
    /// Repository-relative path of the file being edited.
    pub(super) path: String,
    /// The `HEAD` version, read-only; `None` for a file `HEAD` doesn't have.
    head: Option<Entity<EditorState>>,
    /// The working copy, editable.
    working: Entity<EditorState>,
    /// The text `HEAD` has, compared against as the user types.
    head_text: String,
    /// The file's bytes on disk when it was opened or last saved, to notice outside writes.
    disk: String,
    /// The editor's text when it was opened or last saved.
    clean: String,
    pub(super) dirty: bool,
    saving: bool,
    error: Option<SharedString>,
    head_rows: Option<LineDecorationCollection>,
    working_rows: LineDecorationCollection,
    _subscription: Subscription,
}

/// What a background read of a file to edit returns.
struct Loaded {
    path: String,
    text: String,
    head: Option<String>,
}

/// Paints the rows that differ from the other side.
struct ChangedRows {
    rows: Rc<Vec<usize>>,
    removed: bool,
}

impl LineDecorationProvider for ChangedRows {
    fn line_decorations(&self, visible: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let (color, icon) = if self.removed {
            (cx.theme().danger, IconName::Minus)
        } else {
            (cx.theme().success, IconName::Plus)
        };
        let icon = icon.path();
        let start = self.rows.partition_point(|row| *row < visible.start);
        self.rows[start..]
            .iter()
            .copied()
            .take_while(|row| *row < visible.end)
            .map(|row| {
                LineDecoration::new(row)
                    .with_background(color.opacity(0.14))
                    .with_gutter_icon(icon.clone(), color)
            })
            .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

impl ReviewView {
    /// Whether the selected file can be opened in the editor.
    pub(super) fn can_edit(&self, change: &FileChange) -> bool {
        matches!(self.scope, DiffScope::WorkingTree)
            && !change.binary
            && change.kind != ChangeKind::Deleted
    }

    /// Whether the editor, not the diff, shows for `path`.
    pub(super) fn editing_path(&self, path: &str) -> bool {
        self.edit_open && self.editing.as_ref().is_some_and(|edit| edit.path == path)
    }

    /// Whether `path` has edits that are not saved yet.
    pub(super) fn has_unsaved_edits(&self, path: &str) -> bool {
        self.editing
            .as_ref()
            .is_some_and(|edit| edit.path == path && edit.dirty)
    }

    /// Opens the selected file in the editor, reading it from disk unless it is already open.
    pub(super) fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self.selected_change().cloned() else {
            return;
        };
        if !self.can_edit(&change) {
            return;
        }
        if let Some(edit) = &self.editing {
            if edit.path == change.path {
                self.edit_open = true;
                cx.notify();
                return;
            }
            if edit.dirty {
                self.action_error = Some(
                    format!(
                        "Save or discard your edits to {} before editing another file.",
                        edit.path
                    )
                    .into(),
                );
                cx.notify();
                return;
            }
        }
        self.editing = None;
        self.edit_open = true;
        self.edit_loading = true;
        self.action_error = None;
        let worktree = self.worktree.clone();
        let head_path = change
            .old_path
            .clone()
            .unwrap_or_else(|| change.path.clone());
        let path = change.path.clone();
        self._edit_task = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { read_for_edit(&worktree, path, &head_path) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.edit_loading = false;
                match result {
                    Ok(loaded) => this.install_editor(loaded, window, cx),
                    Err(error) => {
                        this.edit_open = false;
                        this.action_error = Some(error.into());
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn install_editor(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_deref() != Some(loaded.path.as_str()) || !self.edit_open {
            // The user moved on while the file was read.
            self.edit_open = false;
            return;
        }
        let language = language_for(&loaded.path);
        let working = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language.clone())
                .soft_wrap(false)
                .line_number(true)
                .default_value(loaded.text.clone())
        });
        let head = loaded.head.as_ref().map(|text| {
            cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(language.clone())
                    .soft_wrap(false)
                    .line_number(true)
                    .default_value(text.clone())
            })
        });
        let clean = working.read(cx).text().to_string();
        let head_text = loaded.head.unwrap_or_default();
        let (removed, added) = changed_rows(&head_text, &clean);
        let working_rows = working.update(cx, |state, cx| {
            state.create_line_decorations_collection(
                Rc::new(ChangedRows {
                    rows: Rc::new(added),
                    removed: false,
                }),
                cx,
            )
        });
        let head_rows = head.as_ref().map(|head| {
            head.update(cx, |state, cx| {
                state.create_line_decorations_collection(
                    Rc::new(ChangedRows {
                        rows: Rc::new(removed),
                        removed: true,
                    }),
                    cx,
                )
            })
        });
        let subscription =
            cx.subscribe_in(&working, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited(cx);
                }
            });
        working.update(cx, |state, cx| state.focus(window, cx));
        self.editing = Some(DiffEdit {
            path: loaded.path,
            head,
            working,
            head_text,
            disk: loaded.text,
            clean,
            dirty: false,
            saving: false,
            error: None,
            head_rows,
            working_rows,
            _subscription: subscription,
        });
    }

    /// The working copy changed: mark it dirty and repaint the changed rows.
    fn edited(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.editing else {
            return;
        };
        let text = edit.working.read(cx).text().to_string();
        edit.dirty = text != edit.clean;
        edit.error = None;
        let (removed, added) = changed_rows(&edit.head_text, &text);
        edit.working_rows.set_provider(
            Rc::new(ChangedRows {
                rows: Rc::new(added),
                removed: false,
            }),
            cx,
        );
        if let Some(rows) = &edit.head_rows {
            rows.set_provider(
                Rc::new(ChangedRows {
                    rows: Rc::new(removed),
                    removed: true,
                }),
                cx,
            );
        }
        cx.notify();
    }

    /// Writes the working copy to disk, unless the file changed there since it was opened.
    pub(super) fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.editing else {
            return;
        };
        if !edit.dirty || edit.saving {
            return;
        }
        edit.saving = true;
        edit.error = None;
        let text = edit.working.read(cx).text().to_string();
        let expected = edit.disk.clone();
        let path = edit.path.clone();
        let worktree = self.worktree.clone();
        let written = text.clone();
        self._edit_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { write_edit(&worktree, &path, &expected, &written) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(edit) = &mut this.editing else {
                    return;
                };
                edit.saving = false;
                match result {
                    Ok(()) => {
                        edit.disk = text.clone();
                        let now = edit.working.read(cx).text().to_string();
                        edit.clean = text;
                        edit.dirty = now != edit.clean;
                        this.load_changes(cx);
                        cx.emit(ReviewEvent::ChangesReverted);
                    }
                    Err(error) => edit.error = Some(error.into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Goes back to the diff, keeping any edits for later.
    pub(super) fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.edit_open = false;
        self.edit_loading = false;
        cx.notify();
    }

    /// Throws the edits away and goes back to the diff.
    pub(super) fn discard_edits(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        self.edit_open = false;
        self.edit_loading = false;
        cx.notify();
    }

    /// Drops the editor when the review moves to another worktree or scope.
    pub(super) fn reset_editor(&mut self) {
        self.editing = None;
        self.edit_open = false;
        self.edit_loading = false;
        self._edit_task = Task::ready(());
    }

    /// The buttons the path bar shows while the editor is open.
    pub(super) fn render_edit_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let edit = self.editing.as_ref();
        let dirty = edit.is_some_and(|edit| edit.dirty);
        let saving = edit.is_some_and(|edit| edit.saving);
        h_flex()
            .gap_2()
            .when_some(edit.and_then(|edit| edit.error.clone()), |this, error| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(palette.removed)
                        .child(error),
                )
            })
            .when(dirty && !saving, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Unsaved"),
                )
            })
            .when(dirty, |this| {
                this.child(
                    Button::new("review-edit-discard")
                        .ghost()
                        .small()
                        .label("Discard edits")
                        .disabled(saving)
                        .tooltip("Throw away the edits you haven't saved")
                        .on_click(cx.listener(|this, _, _, cx| this.discard_edits(cx))),
                )
            })
            .child(
                Button::new("review-edit-close")
                    .outline()
                    .small()
                    .label("Back to diff")
                    .tooltip("Show the diff again; unsaved edits are kept")
                    .on_click(cx.listener(|this, _, _, cx| this.close_editor(cx))),
            )
            .child(
                Button::new("review-edit-save")
                    .primary()
                    .small()
                    .label("Save")
                    .loading(saving)
                    .disabled(!dirty || saving)
                    .tooltip("Write this file to disk (\u{2318}S)")
                    .on_click(cx.listener(|this, _, _, cx| this.save_edit(cx))),
            )
            .into_any_element()
    }

    /// The editor in place of the diff: the working copy, and `HEAD` beside it in the split
    /// layout.
    pub(super) fn render_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.edit_loading {
            return self.render_loading("Opening file\u{2026}", cx);
        }
        let Some(edit) = &self.editing else {
            return self.render_loading("Opening file\u{2026}", cx);
        };
        let split = self.diff.read(cx).mode() == DiffMode::Split;
        let working = editor_pane("Working copy", &edit.working, false, cx);
        let body = match (&edit.head, split) {
            (Some(head), true) => h_flex()
                .size_full()
                .min_w_0()
                .min_h_0()
                .child(editor_pane("HEAD", head, true, cx))
                .child(div().w_px().h_full().bg(cx.theme().border))
                .child(working)
                .into_any_element(),
            _ => working,
        };
        div()
            .id("review-editor")
            .size_full()
            .min_w_0()
            .min_h_0()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let modifiers = &event.keystroke.modifiers;
                let save_key = if cfg!(target_os = "macos") {
                    modifiers.platform
                } else {
                    modifiers.control
                };
                if save_key && event.keystroke.key.as_str() == "s" {
                    this.save_edit(cx);
                    cx.stop_propagation();
                }
            }))
            .child(body)
            .into_any_element()
    }
}

fn editor_pane(
    label: &'static str,
    state: &Entity<EditorState>,
    readonly: bool,
    cx: &App,
) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(
            div()
                .flex_none()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .border_b_1()
                .border_color(cx.theme().border)
                .child(if readonly {
                    format!("{label} (read-only)")
                } else {
                    label.to_string()
                }),
        )
        .child(
            div().flex_1().min_h_0().child(
                Editor::new(state)
                    .readonly(readonly)
                    .bordered(false)
                    .size_full(),
            ),
        )
        .into_any_element()
}

/// The highlighting name for a file, from its extension (`"text"` when it has none).
fn language_for(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_lowercase)
        .unwrap_or_else(|| "text".to_string())
}

fn repo_root(worktree: &Path) -> Result<PathBuf, String> {
    tempa_git::Repo::discover(worktree)
        .map(|repo| repo.root().to_path_buf())
        .map_err(|error| error.to_string())
}

/// Reads a file to edit and its `HEAD` version. Runs on the background executor.
fn read_for_edit(worktree: &Path, path: String, head_path: &str) -> Result<Loaded, String> {
    let root = repo_root(worktree)?;
    let bytes = std::fs::read(root.join(&path))
        .map_err(|error| format!("Couldn't read {path}: {error}"))?;
    let text = editable_text(&path, bytes)?;
    let head = tempa_git::head_text(worktree, head_path).map_err(|error| error.to_string())?;
    Ok(Loaded { path, text, head })
}

/// The bytes of a file as text the editor can take, or why it can't.
fn editable_text(path: &str, bytes: Vec<u8>) -> Result<String, String> {
    if bytes.len() > MAX_EDIT_BYTES {
        return Err(format!(
            "{path} is too large to edit here ({} KB).",
            bytes.len() / 1024
        ));
    }
    if bytes.contains(&0) {
        return Err(format!(
            "{path} looks like a binary file, so it can't be edited here."
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| format!("{path} isn't UTF-8 text, so it can't be edited here."))
}

/// Writes `text` to the file, unless what is on disk is no longer `expected`. Runs on the
/// background executor.
fn write_edit(worktree: &Path, path: &str, expected: &str, text: &str) -> Result<(), String> {
    let root = repo_root(worktree)?;
    let file = root.join(path);
    let current = std::fs::read(&file).map_err(|error| format!("Couldn't read {path}: {error}"))?;
    if current != expected.as_bytes() {
        return Err(format!(
            "{path} changed on disk since you opened it. Discard your edits to see the new version."
        ));
    }
    std::fs::write(&file, text).map_err(|error| format!("Couldn't save {path}: {error}"))
}

/// The rows of `old` that `new` no longer has and the rows of `new` that `old` didn't have,
/// both zero-based and ascending.
pub(super) fn changed_rows(old: &str, new: &str) -> (Vec<usize>, Vec<usize>) {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a = &old[prefix..old.len() - suffix];
    let b = &new[prefix..new.len() - suffix];
    let mut removed = Vec::new();
    let mut added = Vec::new();
    if a.is_empty() || b.is_empty() || a.len().saturating_mul(b.len()) > MAX_DIFF_CELLS {
        removed.extend((0..a.len()).map(|row| prefix + row));
        added.extend((0..b.len()).map(|row| prefix + row));
        return (removed, added);
    }
    // Longest common subsequence of the changed middle, filled from the end.
    let width = b.len() + 1;
    let mut table = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i * width + j] = if a[i] == b[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            removed.push(prefix + i);
            i += 1;
        } else {
            added.push(prefix + j);
            j += 1;
        }
    }
    removed.extend((i..a.len()).map(|row| prefix + row));
    added.extend((j..b.len()).map(|row| prefix + row));
    (removed, added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_only_the_lines_that_changed() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nB\nc\nd\ne\n";
        assert_eq!(changed_rows(old, new), (vec![1], vec![1, 4]));
    }

    #[test]
    fn a_new_file_is_all_added_and_an_unchanged_one_has_nothing() {
        assert_eq!(changed_rows("", "x\ny"), (vec![], vec![0, 1]));
        assert_eq!(changed_rows("x\ny\n", "x\ny\n"), (vec![], vec![]));
        assert_eq!(changed_rows("x\r\ny\r\n", "x\ny\n"), (vec![], vec![]));
    }

    #[test]
    fn keeps_moved_lines_matched() {
        let old = "keep\nmove\nend";
        let new = "keep\nnew\nmove\nend";
        assert_eq!(changed_rows(old, new), (vec![], vec![1]));
        let (removed, added) = changed_rows("1\n2\n3\n4", "1\n3\n4\n5");
        assert_eq!((removed, added), (vec![1], vec![3]));
    }

    #[test]
    fn refuses_binary_and_large_files() {
        assert!(editable_text("a.png", vec![0x89, 0, 1]).is_err());
        assert!(editable_text("big.txt", vec![b'a'; MAX_EDIT_BYTES + 1]).is_err());
        assert!(editable_text("bad.txt", vec![0xff, 0xfe, b'a']).is_err());
        assert_eq!(
            editable_text("ok.rs", b"fn main() {}\n".to_vec()).unwrap(),
            "fn main() {}\n"
        );
    }

    #[test]
    fn saves_only_over_the_version_that_was_opened() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-q"]);
        std::fs::write(root.join("f.txt"), "one\n").unwrap();
        write_edit(root, "f.txt", "one\n", "two\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "two\n"
        );
        let error = write_edit(root, "f.txt", "one\n", "three\n").unwrap_err();
        assert!(error.contains("changed on disk"), "{error}");
        assert_eq!(
            std::fs::read_to_string(root.join("f.txt")).unwrap(),
            "two\n"
        );
    }

    #[test]
    fn picks_the_language_from_the_extension() {
        assert_eq!(language_for("src/main.RS"), "rs");
        assert_eq!(language_for("Makefile"), "text");
    }
}

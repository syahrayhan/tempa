//! The open file: one subheader of breadcrumbs and actions, the file, and the tree beside it.

use super::*;
use crate::preview_view::{PreviewKind, PreviewView, detect_preview_kind};
use crate::workspace::open_in;
use crate::workspace::scrolls_sideways;
use gpui_kit::component::{
    Selectable as _,
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
};
use gpui_kit::uniform_list;
use gpui_kit::{ScrollHandle, WeakEntity};
use std::sync::Arc;
use tree::Listing;

/// The tree's narrowest and widest column, and the width the file keeps beside it.
const TREE_WIDTH: (f32, f32) = (160., 560.);
const FILE_MIN_WIDTH: f32 = 256.;
/// How long "Copied" stays on the copy button.
const COPIED: std::time::Duration = std::time::Duration::from_secs(2);

/// The largest text "Load anyway" reads.
const WHOLE_BYTES: u64 = 32 * 1024 * 1024;

/// What the subheader holds besides the view's own fields.
#[derive(Default)]
pub(super) struct Chrome {
    pub prefs: FileViewSettings,
    /// The rendered view and the file it shows.
    pub rendered: Option<(PathBuf, Entity<PreviewView>)>,
    /// Lines wrap, when the user changed it here.
    pub wrap: Option<bool>,
    pub svg_source: bool,
    pub copied: bool,
    pub crumbs: ScrollHandle,
    /// Open the editor on the next frame: the file turned out to be text.
    pub auto_edit: bool,
    /// The user asked for this file, so its editor takes the keyboard.
    pub want_focus: bool,
    /// Shown in a dialog over the chat: no tree and no preview browser.
    pub dialog: bool,
    /// All the lines of a file too large for the editor, when the user asked for them.
    pub whole: Option<(FileKey, Arc<Vec<SharedString>>)>,
    /// Some of those lines are too long to lay out and were cut.
    pub whole_cut: bool,
}

/// How a file can be looked at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    /// Text, in the editor.
    Source,
    /// Drawn, with no source to switch to.
    Drawn,
    /// Both, and which one is wanted.
    Either { drawn: bool },
}

impl FileExplorerView {
    pub(crate) fn set_in_dialog(&mut self) {
        self.chrome.dialog = true;
    }

    /// The file on show, as the view takes it.
    pub(crate) fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub(crate) fn set_prefs(&mut self, prefs: FileViewSettings, cx: &mut Context<Self>) {
        self.chrome.prefs = prefs;
        cx.notify();
    }

    fn edit_prefs(&mut self, edit: impl FnOnce(&mut FileViewSettings), cx: &mut Context<Self>) {
        edit(&mut self.chrome.prefs);
        cx.emit(FileExplorerEvent::PrefsChanged(self.chrome.prefs));
        cx.notify();
    }

    fn look(&self, rel: &str) -> Look {
        let prefs = &self.chrome.prefs;
        match detect_preview_kind(Path::new(rel)) {
            PreviewKind::Code => Look::Source,
            PreviewKind::Markdown => Look::Either {
                drawn: prefs.render_markdown,
            },
            PreviewKind::Html => Look::Either {
                drawn: prefs.render_html,
            },
            PreviewKind::Table => Look::Either {
                drawn: prefs.render_table,
            },
            PreviewKind::Mermaid => Look::Either {
                drawn: prefs.render_mermaid,
            },
            PreviewKind::Svg => Look::Either {
                drawn: !self.chrome.svg_source,
            },
            _ => Look::Drawn,
        }
    }

    pub(super) fn wants_drawn(&self, rel: &str) -> bool {
        matches!(self.look(rel), Look::Drawn | Look::Either { drawn: true })
    }

    /// The editor that is on screen.
    pub(super) fn visible_editor(&self, rel: &str) -> Option<&Entity<WorkingCopy>> {
        self.editors
            .get(&self.key(rel))
            .map(|(editor, _)| editor)
            .filter(|_| !self.preview_over_edits)
    }

    pub(super) fn set_drawn(
        &mut self,
        rel: &str,
        drawn: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match detect_preview_kind(Path::new(rel)) {
            PreviewKind::Markdown => self.edit_prefs(|prefs| prefs.render_markdown = drawn, cx),
            PreviewKind::Html => self.edit_prefs(|prefs| prefs.render_html = drawn, cx),
            PreviewKind::Table => self.edit_prefs(|prefs| prefs.render_table = drawn, cx),
            PreviewKind::Mermaid => self.edit_prefs(|prefs| prefs.render_mermaid = drawn, cx),
            PreviewKind::Svg => self.chrome.svg_source = !drawn,
            _ => return,
        }
        // The drawn view reads the disk again, so it shows what was just written.
        self.chrome.rendered = None;
        if drawn {
            self.back_to_preview(cx);
        } else {
            self.open_editor(window, cx);
            self.take_focus(window, cx);
        }
        cx.notify();
    }

    /// Opens what the frame needs before it is drawn: the editor of a text file, or the
    /// drawn view of this file.
    pub(super) fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let auto = std::mem::take(&mut self.chrome.auto_edit);
        if let Some((key, file, text)) = self.fresh.take()
            && let Some((editor, _)) = self.editors.get(&key)
            && self.unwritten_editor(&key, cx).is_none()
            && !editor.read(cx).is(&text)
        {
            editor
                .clone()
                .update(cx, |editor, cx| editor.take(file, text, window, cx));
        }
        let Some(rel) = self.selected.clone() else {
            self.chrome.rendered = None;
            return;
        };
        if self.visible_editor(&rel).is_some() {
            return;
        }
        if self.preview_over_edits || self.wants_drawn(&rel) {
            let path = self.root.join(&rel);
            if self
                .chrome
                .rendered
                .as_ref()
                .is_none_or(|(p, _)| *p != path)
            {
                let (root, file) = (self.root.clone(), path.clone());
                let view = cx.new(|cx| PreviewView::new(root, Some(file), window, cx));
                self.chrome.rendered = Some((path, view));
            }
        } else if auto && !self.opening_editor && !self.editors.contains_key(&self.key(&rel)) {
            self.open_working_copy(self.key(&rel), None, window, cx);
        }
    }

    /// The loaded lines of `rel`.
    pub(super) fn whole_lines(&self, rel: &str) -> Option<&Arc<Vec<SharedString>>> {
        let (key, lines) = self.chrome.whole.as_ref()?;
        (key.root == self.root && key.path == rel).then_some(lines)
    }

    /// Reads all of `rel`, up to [`WHOLE_BYTES`], off the UI thread.
    pub(super) fn load_whole(&mut self, rel: String, cx: &mut Context<Self>) {
        let key = self.key(&rel);
        let path = self.root.join(&rel);
        cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { read_whole(&path) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.root != key.root || this.selected.as_ref() != Some(&key.path) {
                    return;
                }
                match read {
                    Ok((lines, cut)) => {
                        this.chrome.whole = Some((key, Arc::new(lines)));
                        this.chrome.whole_cut = cut;
                    }
                    Err(error) => this.edit_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_contents(&mut self, rel: &str, cx: &mut Context<Self>) {
        let Some(text) = self.shown_content(rel, cx) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.chrome.copied = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED).await;
            let _ = this.update(cx, |this, cx| {
                this.chrome.copied = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wrap = !self.chrome.wrap.unwrap_or_else(theme::code_wrap);
        self.chrome.wrap = Some(wrap);
        for (editor, _) in self.editors.values() {
            let input = editor.read(cx).input.clone();
            input.update(cx, |input, cx| input.set_soft_wrap(wrap, window, cx));
        }
        cx.notify();
    }

    pub(super) fn open_in_editor(&mut self, app: PathBuf, rel: &str, cx: &mut Context<Self>) {
        let file = self.root.join(rel);
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move { open_in::open(&app, &file) })
                .await;
            if let Err(error) = opened {
                let _ = this.update(cx, |this, cx| {
                    this.edit_error = Some(format!("Can't open the file: {error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The column of the open file, with the tree beside it.
    pub(super) fn render_surface(
        &mut self,
        rel: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = self.render_subheader(rel, cx);
        let body = self.render_file(rel, palette, cx);
        let file = v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .children(self.render_detached_box(cx))
            .child(body)
            .into_any_element();
        // A file from elsewhere has no place in this folder's tree.
        let split = if self.chrome.prefs.explorer_open && !outside(rel) && !self.chrome.dialog {
            let tree = self.render_tree(cx);
            let owner = cx.entity().downgrade();
            h_resizable("file-split")
                .on_resize(move |state, _, cx| {
                    let Some(width) = state.read(cx).sizes().last().copied() else {
                        return;
                    };
                    let width = f32::from(width).clamp(TREE_WIDTH.0, TREE_WIDTH.1) as u32;
                    let _ = owner.update(cx, |this, cx| {
                        this.edit_prefs(|prefs| prefs.explorer_width = width, cx)
                    });
                })
                .child(
                    resizable_panel()
                        .size_range(px(FILE_MIN_WIDTH)..px(f32::MAX))
                        .child(file),
                )
                .child(
                    resizable_panel()
                        .size(px(self.chrome.prefs.explorer_width as f32))
                        .size_range(px(TREE_WIDTH.0)..px(TREE_WIDTH.1))
                        .child(
                            div()
                                .size_full()
                                .border_l_1()
                                .border_color(cx.theme().border)
                                .child(tree),
                        ),
                )
                .into_any_element()
        } else {
            file
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(header)
            .child(div().flex_1().min_h_0().child(split))
            .into_any_element()
    }

    fn render_crumbs(&self, rel: &str, cx: &mut Context<Self>) -> AnyElement {
        if outside(rel) {
            // Its whole path, and no folders to step through.
            return div()
                .id("file-crumbs")
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis_start()
                .child(rel.to_string())
                .test_support()
                .into_any_element();
        }
        let root = self
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parts: Vec<&str> = rel.split('/').collect();
        let muted = cx.theme().muted_foreground;
        let mut row = h_flex()
            .id("file-crumbs")
            .test_support()
            .flex_1()
            .min_w_0()
            .items_center()
            .text_xs()
            .overflow_x_scroll()
            .on_scroll(scrolls_sideways)
            .track_scroll(&self.chrome.crumbs)
            .child(
                div()
                    .flex_none()
                    .max_w(px(160.))
                    .truncate()
                    .text_color(muted)
                    .child(root),
            );
        let mut folder = String::new();
        for (index, part) in parts.iter().enumerate() {
            let owner = cx.entity().downgrade();
            let inside = folder.clone();
            let entries = match self.listings.get(&inside) {
                Some(Listing::Ready(entries)) => Some(entries.clone()),
                _ => None,
            };
            let failed = match self.listings.get(&inside) {
                Some(Listing::Failed(error)) => Some(error.clone()),
                _ => None,
            };
            folder = join_rel(&folder, part);
            let last = index + 1 == parts.len();
            row = row
                .child(
                    Button::new(("file-crumb", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronRight)
                        .accessibility_label(format!("Show what is beside {part}"))
                        .dropdown_menu(move |mut menu, _, cx| {
                            let Some(entries) = &entries else {
                                load_folder(&owner, inside.clone(), cx);
                                let note =
                                    failed.clone().unwrap_or("Loading folder\u{2026}".into());
                                return menu.item(PopupMenuItem::new(note).disabled(true));
                            };
                            menu = menu.scrollable(true);
                            for entry in entries {
                                let (owner, rel) = (owner.clone(), entry.rel.clone());
                                let is_dir = entry.is_dir;
                                let icon = if is_dir {
                                    IconName::Folder
                                } else {
                                    tree::file_icon(&entry.name)
                                };
                                menu = menu.item(
                                    PopupMenuItem::new(entry.name.clone())
                                        .icon(Icon::new(icon))
                                        .on_click(move |_, window, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.go_to(&rel, is_dir, window, cx)
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .max_w(px(160.))
                        .truncate()
                        .when(last, |crumb| {
                            crumb.font_weight(gpui_kit::FontWeight::MEDIUM)
                        })
                        .when(!last, |crumb| crumb.text_color(muted))
                        .child(SharedString::from(part.to_string())),
                );
        }
        row.into_any_element()
    }

    /// A pick in a breadcrumb menu: a file opens, a folder is shown in the tree.
    pub(crate) fn go_to(
        &mut self,
        rel: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_dir {
            return self.pick_file(rel, false, window, cx);
        }
        self.open_ancestors(rel, cx);
        self.expanded.insert(rel.to_string());
        self.rows_changed();
        self.load_dirs(vec![rel.to_string()], cx);
        self.reveal = Some(rel.to_string());
        if self.chrome.dialog {
            cx.emit(FileExplorerEvent::Open {
                rel: rel.to_string(),
                kept: false,
            });
        } else if !self.chrome.prefs.explorer_open {
            self.edit_prefs(|prefs| prefs.explorer_open = true, cx);
        }
        cx.notify();
    }

    fn render_subheader(&self, rel: &str, cx: &mut Context<Self>) -> AnyElement {
        let editor = self.visible_editor(rel).cloned();
        let path = rel.to_string();
        let lines = matches!(self.preview, Some(Preview::Text { .. }));
        let whole = editor.is_some()
            // Cut lines are not the file: nothing to copy as its contents.
            || (self.whole_lines(rel).is_some() && !self.chrome.whole_cut)
            || matches!(
                self.preview,
                Some(Preview::Text {
                    truncated: false,
                    ..
                })
            );
        let as_text = editor.is_some() || (lines && !self.wants_drawn(rel));
        let wrap = self.chrome.wrap.unwrap_or_else(theme::code_wrap);
        let kind = detect_preview_kind(Path::new(rel));
        let icon_button = |id: &'static str, icon: IconName, label: &'static str| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .tooltip(label)
                .accessibility_label(label)
        };
        let mut bar = h_flex()
            .flex_none()
            .items_center()
            .h(px(28.))
            .mb(px(12.))
            .px_3()
            .gap_2()
            .child(self.render_crumbs(rel, cx));
        if let Some(editor) = &editor {
            let copy = editor.read(cx);
            let (saving, dirty) = (copy.saving, copy.dirty);
            let failed = copy.error.is_some() || copy.conflict;
            if dirty {
                bar = bar.child(div().flex_none().text_xs().child("Unsaved"));
            }
            if dirty && failed {
                bar = bar.child(
                    Button::new("file-edit-discard")
                        .ghost()
                        .xsmall()
                        .label("Discard edits")
                        .disabled(saving)
                        .on_click(cx.listener(|this, _, _, cx| this.discard_edits(cx))),
                );
            }
        }
        // Open in: the editors on this computer, and the folder that holds the file.
        let (owner, file) = (cx.entity().downgrade(), path.clone());
        bar = bar.child(
            icon_button("file-open-in", IconName::ExternalLink, "Open in").dropdown_menu(
                move |mut menu, _, _| {
                    for (app, location) in open_in::installed() {
                        let (owner, file, location) =
                            (owner.clone(), file.clone(), location.clone());
                        menu =
                            menu.item(PopupMenuItem::new(app.label).on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.open_in_editor(location.clone(), &file, cx)
                                });
                            }));
                    }
                    let (owner, file) = (owner.clone(), file.clone());
                    menu.item(
                        PopupMenuItem::new(tree::REVEAL_LABEL).on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| this.reveal_path(&file, cx));
                        }),
                    )
                },
            ),
        );
        if as_text {
            let label = if wrap {
                "Disable word wrap"
            } else {
                "Enable word wrap"
            };
            bar = bar.child(
                icon_button("file-wrap", IconName::TextWrap, label)
                    .when(wrap, |button| button.selected(true))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_wrap(window, cx))),
            );
        }
        if let Look::Either { .. } = self.look(rel) {
            let drawn = editor.is_none() && (self.wants_drawn(rel) || self.preview_over_edits);
            let (label, icon) = match (kind, drawn) {
                (PreviewKind::Markdown, true) => ("Show markdown source", IconName::Code),
                (PreviewKind::Markdown, false) => ("Show rendered markdown", IconName::Eye),
                (PreviewKind::Table, true) => ("Show source", IconName::Code),
                (PreviewKind::Table, false) => ("Show table", IconName::Table),
                (PreviewKind::Html, true) => ("Show HTML source", IconName::Code),
                (PreviewKind::Html, false) => ("Show rendered page", IconName::Eye),
                (PreviewKind::Mermaid, true) => ("Show Mermaid source", IconName::Code),
                (PreviewKind::Mermaid, false) => ("Show rendered diagram", IconName::Eye),
                (_, true) => ("Show source", IconName::Code),
                (_, false) => ("Show image", IconName::Eye),
            };
            let target = path.clone();
            bar = bar.child(icon_button("file-rendered", icon, label).on_click(
                cx.listener(move |this, _, window, cx| this.set_drawn(&target, !drawn, window, cx)),
            ));
        }
        if whole {
            let target = path.clone();
            let (icon, label) = if self.chrome.copied {
                (IconName::Check, "Copied")
            } else {
                (IconName::Copy, "Copy contents")
            };
            bar = bar.child(
                icon_button("file-copy", icon, label)
                    .on_click(cx.listener(move |this, _, _, cx| this.copy_contents(&target, cx))),
            );
        }
        // The preview browser is the macOS web view.
        // The browser would load what lies beside an HTML file, so only the folder's own.
        if cfg!(target_os = "macos")
            && !outside(rel)
            && !self.chrome.dialog
            && matches!(kind, PreviewKind::Html | PreviewKind::Pdf)
        {
            let file = self.root.join(rel);
            bar = bar.child(
                icon_button(
                    "file-browser",
                    IconName::Globe,
                    "Open file in preview browser",
                )
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(FileExplorerEvent::OpenInBrowser(file.clone()))
                })),
            );
        }
        if let Some(editor) = &editor {
            let copy = editor.read(cx);
            let (saving, dirty, conflict) = (copy.saving, copy.dirty, copy.conflict);
            let (comment, target) = (editor.clone(), path.clone());
            let saved = editor.clone();
            bar = bar
                .child(
                    icon_button(
                        "file-comment",
                        IconName::MessageSquare,
                        "Comment on the selected lines",
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.comment_on_selection(&target, &comment, window, cx)
                    })),
                )
                .child(
                    icon_button("file-edit-save", IconName::Save, "Save file")
                        .loading(saving)
                        .disabled(!dirty || saving || conflict)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            saved.update(cx, |edit, cx| edit.save(cx))
                        })),
                );
        }
        if outside(rel) {
            return bar
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Read only"),
                )
                .into_any_element();
        }
        if self.chrome.dialog {
            return bar.into_any_element();
        }
        // The same as the tree's "Add to chat", for the file on screen.
        let mentioned = path.clone();
        bar = bar.child(
            icon_button(
                "file-add-to-chat",
                IconName::MessageSquarePlus,
                "Add to chat",
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(FileExplorerEvent::MentionFile(mentioned.clone()))
            })),
        );
        let shown = self.chrome.prefs.explorer_open;
        let label = if shown {
            "Hide file explorer"
        } else {
            "Show file explorer"
        };
        bar.child(
            icon_button("file-explorer-toggle", IconName::PanelRight, label)
                .when(shown, |button| button.selected(true))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_prefs(|prefs| prefs.explorer_open = !shown, cx)
                })),
        )
        .into_any_element()
    }

    /// The file itself: its editor, its drawn view, or its lines read only.
    fn render_file(&self, rel: &str, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: String, color| {
            div()
                .flex_none()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(color)
                .child(text)
        };
        let column = v_flex()
            .flex_1()
            .min_h_0()
            .when_some(self.edit_error.clone(), |column, error| {
                column.child(note(error, cx.theme().danger))
            });
        if let Some(editor) = self.visible_editor(rel) {
            let error = editor.read(cx).error.as_ref().map(ToString::to_string);
            return column
                .when_some(error, |column, error| {
                    column.child(note(error, cx.theme().danger))
                })
                // shortcut: the editor cannot hold boxes between its lines, so they sit
                // above it; move them inline when the editor supports it.
                .children(self.comment_boxes(rel, None, cx))
                .child(div().flex_1().min_h_0().child(editor.clone()))
                .into_any_element();
        }
        if let Some((_, view)) = &self.chrome.rendered
            && (self.preview_over_edits || self.wants_drawn(rel))
        {
            return column
                .child(div().flex_1().min_h_0().child(view.clone()))
                .into_any_element();
        }
        if let Some(lines) = self.whole_lines(rel) {
            return column
                .when(self.chrome.whole_cut, |column| {
                    column.child(
                        note(
                            "Lines longer than 64 KiB are cut.".to_string(),
                            palette.text_faint,
                        )
                        .id("file-lines-cut")
                        .test_support(),
                    )
                })
                // shortcut: the list draws lines of one height, so comment boxes sit
                // above it.
                .children(self.comment_boxes(rel, None, cx))
                .child(self.render_whole(rel, lines.len(), palette, cx))
                .into_any_element();
        }
        let truncated = matches!(
            self.preview,
            Some(Preview::Text {
                truncated: true,
                ..
            })
        );
        let column = column.when(truncated, |column| {
            let target = rel.to_string();
            column.child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(palette.text_faint)
                    .child("Showing the first part of this file.")
                    .child(
                        Button::new("file-load-anyway")
                            .outline()
                            .xsmall()
                            .label("Load anyway")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.load_whole(target.clone(), cx)
                            })),
                    ),
            )
        });
        let body = match &self.preview {
            Some(Preview::Text { lines, .. }) => self.render_lines(rel, lines, palette, cx),
            Some(Preview::Binary) => centered("Binary file", palette),
            Some(Preview::Failed(error)) => v_flex()
                .child(centered(&format!("Can't read file: {error}"), palette))
                .child(centered(
                    &format!("Attempted path: {}", self.root.join(rel).display()),
                    palette,
                ))
                .into_any_element(),
            _ => centered("Loading\u{2026}", palette),
        };
        let wrap = self.chrome.wrap.unwrap_or_else(theme::code_wrap);
        column
            .child(
                div()
                    .id("file-preview-body")
                    .flex_1()
                    .min_h_0()
                    .map(|pane| match self.preview {
                        Some(Preview::Text { .. }) if wrap => pane.overflow_y_scroll(),
                        _ => pane.overflow_scroll().on_scroll(scrolls_sideways),
                    })
                    .child(body),
            )
            .into_any_element()
    }

    /// The numbered lines of a file that has no editor; a click on a number comments on it.
    fn render_lines(
        &self,
        rel: &str,
        lines: &[String],
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = lines.len().to_string().len();
        let wrap = self.chrome.wrap.unwrap_or_else(theme::code_wrap);
        v_flex()
            .px_3()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .children(lines.iter().enumerate().map(|(i, line)| {
                let text = SharedString::from(line.clone());
                v_flex()
                    .child(self.render_line(rel, i, width, text, wrap, palette, cx))
                    .children(self.comment_boxes(rel, Some(i + 1), cx))
            }))
            .into_any_element()
    }

    /// Every line of a file, drawing only the ones on screen.
    fn render_whole(
        &self,
        rel: &str,
        count: usize,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rel = rel.to_string();
        let width = count.to_string().len();
        uniform_list(
            "file-whole",
            count,
            cx.processor(
                move |this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                    let Some(lines) = this.whole_lines(&rel).cloned() else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|i| Some((i, lines.get(i)?.clone())))
                        .map(|(i, line)| this.render_line(&rel, i, width, line, false, palette, cx))
                        .collect()
                },
            ),
        )
        .flex_1()
        .min_h_0()
        .px_3()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_line(
        &self,
        rel: &str,
        index: usize,
        width: usize,
        line: SharedString,
        wrap: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let number = index + 1;
        let path = rel.to_string();
        let selected = self.open_box(cx).is_some_and(|anchor| {
            anchor.path == rel && (anchor.start_index..=anchor.end_index).contains(&index)
        });
        h_flex()
            .gap_3()
            .when(selected, |row| row.bg(cx.theme().muted))
            .child(
                div()
                    .id(("file-line", index))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.click_line(&path, number, event.modifiers().shift, window, cx)
                    }))
                    .flex_none()
                    .w(px(8. * width as f32))
                    .text_right()
                    .text_color(palette.text_faint)
                    .child(format!("{number}")),
            )
            .child(div().when(wrap, |d| d.flex_1().min_w_0()).child(line))
    }
}

/// The lines of the file, and whether any was cut: a line is laid out whole, so it gets
/// no longer than the first read's cap, [`PREVIEW_BYTES`].
fn read_whole(path: &Path) -> Result<(Vec<SharedString>, bool), String> {
    let meta = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !meta.is_file() {
        return Err("Not a regular file".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            use std::io::Read as _;
            file.take(WHOLE_BYTES + 1).read_to_end(&mut bytes)
        })
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > WHOLE_BYTES {
        return Err("This file is over the 32 MiB limit.".into());
    }
    let mut cut = false;
    let lines = String::from_utf8_lossy(&bytes)
        .lines()
        .map(|line| {
            let end = line.floor_char_boundary(PREVIEW_BYTES as usize);
            cut |= end < line.len();
            SharedString::from(line[..end].to_string())
        })
        .collect();
    Ok((lines, cut))
}

/// Lists a folder a breadcrumb menu was opened on before it was read.
fn load_folder(owner: &WeakEntity<FileExplorerView>, rel: String, cx: &mut App) {
    let owner = owner.clone();
    cx.defer(move |cx| {
        let _ = owner.update(cx, |this, cx| {
            if !this.listings.contains_key(&rel) {
                this.load_dirs(vec![rel], cx);
            }
        });
    });
}

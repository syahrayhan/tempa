//! The files of the diff panel: each one's header and menu, the tree beside the diffs, and
//! the bar over the open editor.

use gpui_kit::ClickEvent;
use gpui_kit::assets::IconName as Glyph;
use gpui_kit::component::{input::Input, list::ListItem, scroll::Scrollbar};

use super::*;
use crate::change_tree::{Change, ChangeRow, change_rows};

const ROW_H: f32 = 28.;

impl ReviewView {
    pub(super) fn set_hide_tests(&mut self, hide: bool, cx: &mut Context<Self>) {
        if self.hide_tests == hide {
            return;
        }
        self.hide_tests = hide;
        self.install_files(cx);
        self.keep_selection();
        cx.emit(ReviewEvent::ViewChanged(ViewChange::HideTests(hide)));
        cx.notify();
    }

    pub(super) fn test_file_count(&self) -> usize {
        self.changes
            .iter()
            .filter(|change| is_test_path(&change.path))
            .count()
    }

    /// The tree as it is unfolded now; a filter shows everything it finds.
    fn tree_rows(&self) -> Vec<ChangeRow> {
        let listed: Vec<Change<'_>> = self
            .visible_indices()
            .into_iter()
            .map(|ix| &self.changes[ix])
            .map(|change| (change.path.as_str(), change.additions, change.deletions))
            .collect();
        let filtering = !self.filter_query.is_empty();
        change_rows(&listed, &|folder| {
            filtering || !self.closed_folders.contains(folder)
        })
    }

    /// Opens the folders above `path` and scrolls the tree to it.
    pub(super) fn reveal_in_tree(&mut self, path: &str) {
        self.closed_folders
            .retain(|folder| !path.starts_with(&format!("{folder}/")));
        if let Some(ix) = self.tree_rows().iter().position(|row| row.path == path) {
            self.files_scroll
                .scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    fn toggle_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        if !self.closed_folders.remove(folder) {
            self.closed_folders.insert(folder.to_string());
        }
        cx.notify();
    }

    fn toggle_all_folders(&mut self, cx: &mut Context<Self>) {
        if self.closed_folders.is_empty() {
            self.closed_folders = self
                .tree_rows()
                .into_iter()
                .filter(|row| row.folder)
                .map(|row| row.path)
                .collect();
        } else {
            self.closed_folders.clear();
        }
        cx.notify();
    }

    /// Arrow keys walk the files and `v` marks one viewed, while no box or button has focus.
    pub(super) fn on_files_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() || !self.files_focus.is_focused(window) {
            return;
        }
        match event.keystroke.key.as_str() {
            "down" => self.move_selection(1, cx),
            "up" => self.move_selection(-1, cx),
            "v" => {
                if let Some(path) = self.selected.clone() {
                    self.toggle_viewed(&path, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Picks the file and opens it in the editor.
    #[cfg(test)]
    pub(crate) fn edit_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.changes.iter().any(|change| change.path == path) {
            self.selected = Some(path.to_string());
            self.open_editor(window, cx);
        }
    }

    fn open_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let path = match self.all_repositories {
            // Its first folder names the repository.
            true => path.split_once('/').and_then(|(name, rest)| {
                let found = self
                    .repositories
                    .iter()
                    .find(|(repository, _)| perihelion_git::prefix_of(repository) == name)?;
                Some(found.1.join(rest))
            }),
            false => Some(self.root.join(path)),
        };
        if let Some(path) = path {
            cx.emit(ReviewEvent::OpenFile(path));
        }
    }

    fn toggle_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let collapse = !self.diff.read(cx).is_file_collapsed(path);
        self.note_fold(path, collapse);
        self.diff
            .update(cx, |state, cx| state.set_file_collapsed(path, collapse, cx));
        cx.notify();
    }

    /// The path and the editor's buttons, over an open editor.
    pub(super) fn render_edit_bar(&self, path: &str, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id("review-edit-bar")
            .flex_none()
            .h(theme::layout::dock_tab_h())
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(file_name(path, None, cx).flex_1())
            .child(self.render_edit_actions(cx))
            .into_any_element()
    }

    pub(super) fn render_tree(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let (viewed, total) = self.viewed_progress();
        let rows = Arc::new(self.tree_rows());
        let has_folders = self.changes.iter().any(|change| change.path.contains('/'));
        let open = self.closed_folders.is_empty();
        let (fold_icon, fold_label) = if open {
            (Glyph::ChevronsDownUp, "Collapse all folders")
        } else {
            (Glyph::ChevronsUpDown, "Expand all folders")
        };
        let focused = self.files_focus.is_focused(window) && window.last_input_was_keyboard();
        let owner = cx.entity().downgrade();
        let list = if rows.is_empty() {
            div()
                .px_3()
                .py_4()
                .text_xs()
                .text_center()
                .text_color(muted)
                .child("No files match the filter.")
                .into_any_element()
        } else {
            let count = rows.len();
            div()
                .size_full()
                .relative()
                .child(
                    uniform_list("review-file-rows", count, move |range, _, cx| {
                        let Some(view) = owner.upgrade() else {
                            return Vec::new();
                        };
                        range
                            .map(|ix| tree_row(&rows[ix], &view, focused, cx))
                            .collect()
                    })
                    .size_full()
                    .track_scroll(&self.files_scroll),
                )
                .child(Scrollbar::vertical(&self.files_scroll))
                .into_any_element()
        };
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .flex_none()
                    .h(theme::layout::dock_tab_h())
                    .px_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(muted)
                    .child(
                        div()
                            .flex_1()
                            .px_1()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child("Files"),
                    )
                    .child(if viewed == 0 {
                        total.to_string()
                    } else {
                        format!("{viewed}/{total} viewed")
                    })
                    .when(has_folders, |this| {
                        this.child(
                            Button::new("review-fold-folders")
                                .ghost()
                                .xsmall()
                                .icon(fold_icon)
                                .accessibility_label(fold_label)
                                .tooltip(fold_label)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.toggle_all_folders(cx)),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .p_2()
                    .child(Input::new(&self.filter_input).small()),
            )
            .child(
                div()
                    .id("review-files")
                    .flex_1()
                    .min_h_0()
                    .role(gpui_kit::Role::List)
                    .aria_label("Changed files")
                    .child(list),
            )
            .into_any_element()
    }
}

/// `src/app/` muted, then `main.rs`.
fn file_name(path: &str, color: Option<gpui_kit::Hsla>, cx: &App) -> gpui_kit::Div {
    let (directory, name) = split_path(path);
    h_flex()
        .min_w_0()
        .text_xs()
        .when(!directory.is_empty(), |this| {
            this.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{directory}/")),
            )
        })
        .child(
            div()
                .flex_none()
                .max_w_full()
                .truncate()
                .font_medium()
                .text_color(color.unwrap_or(cx.theme().foreground))
                .child(name.to_string()),
        )
}

fn status(kind: ChangeKind, cx: &App) -> (Glyph, &'static str, gpui_kit::Hsla) {
    let palette = theme::palette(cx);
    match kind {
        ChangeKind::Added => (Glyph::FilePlus, "A", palette.added),
        ChangeKind::Untracked => (Glyph::FilePlus, "U", palette.added),
        ChangeKind::Modified => (Glyph::FileDiff, "M", palette.warning),
        ChangeKind::Deleted => (Glyph::FileMinus, "D", palette.removed),
        ChangeKind::Renamed => (Glyph::FileSymlink, "R", palette.text_secondary),
    }
}

/// The header over one file's diff: a click on the name opens the file, one beside it folds
/// the diff.
pub(super) fn file_header(
    file: &DiffFile,
    owner: &WeakEntity<ReviewView>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let path = file.path().to_string();
    let Some(view) = owner.upgrade() else {
        return div().into_any_element();
    };
    let view = view.read(cx);
    // Only a refresh that is still on its way knows a file the list does not have.
    let Some(change) = view.changes.iter().find(|change| change.path == path) else {
        return file_name(&path, None, cx).into_any_element();
    };
    let (kind, old_path) = (change.kind, change.old_path.clone());
    let viewed = is_viewed(&view.viewed, change);
    let unsaved = view.has_unsaved_edits(&path, cx);
    let focused = view.selected.as_deref() == Some(path.as_str())
        && view.files_focus.is_focused(window)
        && window.last_input_was_keyboard();
    let whitespace_only = view.ignore_whitespace
        && file.additions() + file.deletions() == 0
        && change.additions + change.deletions > 0;
    let (icon, _, color) = status(kind, cx);
    let muted = cx.theme().muted_foreground;
    let (toggle, open) = (owner.clone(), owner.clone());
    let (toggle_path, open_path) = (path.clone(), path.clone());
    let (menu_owner, menu_path) = (owner.clone(), path.clone());
    let (context_owner, context_path) = (owner.clone(), path.clone());
    let note = |text: String| div().flex_none().text_xs().text_color(muted).child(text);
    h_flex()
        .id(SharedString::from(format!("review-header:{path}")))
        .test_support()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .cursor_pointer()
        .when(focused, |this| this.bg(cx.theme().accent))
        .on_click(move |_, _, cx| {
            let _ = toggle.update(cx, |this, cx| this.toggle_file(&toggle_path, cx));
        })
        .child(Icon::new(icon).size(px(14.)).flex_none().text_color(color))
        .child(
            h_flex()
                .id("name")
                .min_w_0()
                .when(viewed, |this| this.opacity(0.55))
                .when(kind != ChangeKind::Deleted, |this| {
                    this.hover(|this| this.underline())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = open.update(cx, |this, cx| this.open_file(&open_path, cx));
                        })
                })
                .child(file_name(&path, None, cx)),
        )
        .children(old_path.map(|old| note(format!("renamed from {old}")).truncate()))
        .when(unsaved, |this| this.child(note("Unsaved".into())))
        .when(viewed, |this| this.child(note("Viewed".into())))
        .when(whitespace_only, |this| {
            this.child(note("Only whitespace changed".into()))
        })
        .child(div().flex_1())
        .child(diff_stat(
            file.additions() as u64,
            file.deletions() as u64,
            cx,
        ))
        .child(
            Button::new("review-file-menu")
                .ghost()
                .xsmall()
                .icon(Glyph::Ellipsis)
                .accessibility_label(format!("Actions for {path}"))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                    file_menu(menu, &menu_path, &menu_owner, window, cx)
                }),
        )
        .context_menu(move |menu, window, cx| {
            file_menu(menu, &context_path, &context_owner, window, cx)
        })
        .into_any_element()
}

/// What can be done with one file, from its header and its row in the tree.
fn file_menu(
    menu: PopupMenu,
    path: &str,
    owner: &WeakEntity<ReviewView>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = owner.upgrade() else {
        return menu;
    };
    let view = view.read(cx);
    let Some(change) = view.changes.iter().find(|change| change.path == path) else {
        return menu;
    };
    let busy = view.is_busy(cx);
    let hunks = view.hunks.get(path).cloned().unwrap_or_default();
    let deletes = deletes_on_revert(change.kind);
    let renamed = change.old_path.is_some();
    // The actions below work on the picked file.
    let act = |run: fn(&mut ReviewView, &mut Window, &mut Context<ReviewView>)| {
        let (owner, path) = (owner.clone(), path.to_string());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = owner.update(cx, |this, cx| {
                this.selected = Some(path.clone());
                run(this, window, cx);
            });
        }
    };
    let mut menu = menu.accessibility_label(format!("Actions for {path}"));
    if view.can_edit(change) {
        menu = menu.item(
            PopupMenuItem::new(if view.has_unsaved_edits(path, cx) {
                "Edit (unsaved)"
            } else {
                "Edit"
            })
            .on_click(act(|this, window, cx| this.open_editor(window, cx))),
        );
    }
    if change.kind != ChangeKind::Deleted {
        menu = menu.item(PopupMenuItem::new("Open file").on_click(act(|this, _, cx| {
            if let Some(path) = this.selected.clone() {
                this.open_file(&path, cx);
            }
        })));
    }
    menu = menu
        .item(PopupMenuItem::new("Copy path").on_click(act(|this, _, cx| {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                this.selected.clone().unwrap_or_default(),
            ))
        })))
        .item(
            PopupMenuItem::new(if is_viewed(&view.viewed, change) {
                "Mark as not viewed"
            } else {
                "Mark as viewed"
            })
            .on_click(act(|this, _, cx| {
                if let Some(path) = this.selected.clone() {
                    this.toggle_viewed(&path, cx);
                }
            })),
        );
    // Staging and reverting take the hunks as they stand against `HEAD`.
    if !view.shown.against_head() {
        return menu;
    }
    // A tracked binary file has no hunks, so there is nothing to restore it from here.
    let revertable = !change.binary || deletes;
    menu = menu
        .separator()
        .item(
            PopupMenuItem::new("Stage")
                .disabled(busy)
                .on_click(act(|this, _, cx| this.stage_selected(true, cx))),
        )
        .item(
            PopupMenuItem::new("Unstage")
                .disabled(busy)
                .on_click(act(|this, _, cx| this.stage_selected(false, cx))),
        );
    // Git diffs a renamed file by its path as one new file, so its hunks cannot be told apart.
    if hunks.len() > 1 && !busy && !renamed {
        let (owner, path) = (owner.clone(), path.to_string());
        menu = menu.submenu("Revert hunk", window, cx, move |menu, _, _| {
            let menu = menu.min_w(px(280.)).accessibility_label("Revert hunk");
            hunks.iter().enumerate().fold(menu, |menu, (index, hunk)| {
                let (owner, path) = (owner.clone(), path.clone());
                let seen = hunk.clone();
                menu.item(
                    PopupMenuItem::new(format!(
                        "{}  +{} \u{2212}{}",
                        hunk.hunk.header, hunk.additions, hunk.deletions
                    ))
                    .on_click(move |_, _, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.selected = Some(path.clone());
                            this.revert_hunk(index, &seen, cx);
                        });
                    }),
                )
            })
        });
    }
    menu.item(
        PopupMenuItem::new(if deletes {
            "Delete file\u{2026}"
        } else {
            "Revert file\u{2026}"
        })
        .danger()
        .disabled(busy || !revertable)
        .on_click(act(|this, window, cx| this.confirm_revert_file(window, cx))),
    )
}

/// One line of the file tree.
fn tree_row(row: &ChangeRow, view: &Entity<ReviewView>, focused: bool, cx: &mut App) -> AnyElement {
    let owner = view.downgrade();
    let indent = px(8. + 12. * row.depth as f32);
    let path = row.path.clone();
    let muted = cx.theme().muted_foreground;
    if row.folder {
        let closed =
            view.read(cx).closed_folders.contains(&path) && view.read(cx).filter_query.is_empty();
        return ListItem::new(SharedString::from(format!("review-folder:{path}")))
            .h(px(ROW_H))
            .w_full()
            .pl(indent)
            .pr_2()
            .accessibility_label(format!(
                "{path}, folder, {}",
                if closed { "collapsed" } else { "expanded" }
            ))
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .text_xs()
                    .child(
                        Icon::new(if closed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(12.))
                        .flex_none()
                        .text_color(muted),
                    )
                    .child(div().min_w_0().truncate().child(row.name.clone())),
            )
            .on_click(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| this.toggle_folder(&path, cx));
            })
            .into_any_element();
    }
    let view = view.read(cx);
    let Some(change) = view.changes.iter().find(|change| change.path == path) else {
        return div().h(px(ROW_H)).into_any_element();
    };
    let kind = change.kind;
    let viewed = is_viewed(&view.viewed, change);
    let selected = view.selected.as_deref() == Some(path.as_str());
    let (_, letter, color) = status(kind, cx);
    let (menu_owner, menu_path) = (owner.clone(), path.clone());
    let (view_owner, view_path) = (owner.clone(), path.clone());
    let viewed_label = if viewed {
        "Mark as not viewed"
    } else {
        "Mark as viewed"
    };
    let group = SharedString::from(format!("review-row:{path}"));
    let item = ListItem::new(SharedString::from(format!("review-file:{path}")))
        .selected(selected)
        .secondary_selected(focused && selected)
        .h(px(ROW_H))
        .w_full()
        .pl(indent)
        .pr_2()
        .accessibility_label(format!(
            "{path}, {}, +{} \u{2212}{}",
            kind_name(kind),
            row.additions,
            row.deletions
        ))
        .child(
            h_flex()
                .group(group.clone())
                .w_full()
                .min_w_0()
                .gap_1p5()
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pl(px(18.))
                        .truncate()
                        .when(viewed, |this| this.opacity(0.55))
                        .child(row.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .when(!viewed, |this| {
                            this.invisible().group_hover(group, |this| this.visible())
                        })
                        .child(
                            Button::new(SharedString::from(format!("review-viewed:{path}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::CircleCheck)
                                .accessibility_label(viewed_label)
                                .tooltip(format!("{viewed_label} (V)"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = view_owner
                                        .update(cx, |this, cx| this.toggle_viewed(&view_path, cx));
                                }),
                        ),
                )
                .child(div().flex_none().text_color(color).child(letter)),
        )
        .on_click(move |_, window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.files_focus.focus(window, cx);
                this.select_path(&path, cx);
            });
        });
    div()
        .id(SharedString::from(format!("review-row-menu:{menu_path}")))
        .child(item)
        .context_menu(move |menu, window, cx| file_menu(menu, &menu_path, &menu_owner, window, cx))
        .into_any_element()
}

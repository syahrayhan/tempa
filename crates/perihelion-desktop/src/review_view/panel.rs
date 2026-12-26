//! The diff panel's frame: its header with the scope menu and the view toggles, and the
//! stacked diffs or the reason there are none.

use gpui_kit::component::{
    combobox::{Combobox, ComboboxEvent, ComboboxState},
    searchable_list::{SearchableListItem, SearchableVec},
    spinner::Spinner,
};

use super::scope::DiffScope;
use super::*;
use gpui_kit::assets::IconName as Glyph;

/// Below this the header has no room for both branch names and keeps the base.
const BOTH_REFS_W: f32 = 660.;
/// Below this the header also drops the totals and the layout switch.
const NARROW_W: f32 = 440.;
/// The file tree's share of the panel when it opens.
const TREE_SHARE: f32 = 0.4;

/// A line of the base menu; the first one lets Perihelion choose.
#[derive(Clone, PartialEq)]
struct BaseRef(Option<String>);

impl SearchableListItem for BaseRef {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        match &self.0 {
            Some(name) => name.clone().into(),
            None => "Automatic".into(),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// The menu of what the branch is compared with.
pub(super) struct BasePicker {
    menu: Entity<ComboboxState<SearchableVec<BaseRef>>>,
    listed: Vec<BaseRef>,
    pub(super) picked: Option<String>,
    _changed: Subscription,
}

impl BasePicker {
    pub(super) fn new(window: &mut Window, cx: &mut Context<ReviewView>) -> Self {
        let menu = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .searchable(true)
        });
        let changed = cx.subscribe(
            &menu,
            |this, _, event: &ComboboxEvent<SearchableVec<BaseRef>>, cx| {
                if let ComboboxEvent::Change(picks) = event
                    && let Some(base) = picks.first()
                {
                    // The scope decides what is picked, not the menu: it may refuse.
                    this.base_picker.listed.clear();
                    this.pick_scope(DiffScope::Branch(base.clone()), cx);
                    cx.notify();
                }
            },
        );
        Self {
            menu,
            listed: Vec::new(),
            picked: None,
            _changed: changed,
        }
    }

    pub(super) fn forget(&mut self) {
        self.listed.clear();
        self.picked = None;
    }
}

/// A quiet icon button of the header.
fn tool(id: &'static str, icon: Glyph, label: impl Into<SharedString>) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .small()
        .icon(icon)
        .accessibility_label(label.clone())
        .tooltip(label)
}

impl ReviewView {
    /// Lists the branches in the base menu.
    fn sync_base_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let DiffScope::Branch(picked) = &self.shown.scope else {
            return;
        };
        let refs: Vec<BaseRef> = std::iter::once(BaseRef(None))
            .chain(self.facts.refs.iter().cloned().map(Some).map(BaseRef))
            .collect();
        if self.base_picker.listed == refs && &self.base_picker.picked == picked {
            return;
        }
        self.base_picker.picked.clone_from(picked);
        self.base_picker.listed.clone_from(&refs);
        let current = [picked.clone()];
        self.base_picker.menu.update(cx, |menu, cx| {
            menu.set_items(SearchableVec::new(refs), window, cx);
            menu.set_selected_values(&current, window, cx);
        });
    }

    /// Whether a git step holds this folder or this view.
    pub(super) fn is_busy(&self, cx: &App) -> bool {
        self.reverting || self.committing || self.git_busy.read(cx).contains(&self.worktree)
    }

    fn render_scope_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity().downgrade();
        let label = SharedString::from(self.shown.scope.label());
        Button::new("review-scope")
            .secondary()
            .xsmall()
            .h(px(24.))
            .min_w_0()
            .max_w(px(260.))
            .child(div().min_w_0().truncate().child(label.clone()))
            .dropdown_caret(true)
            .disabled(self.is_busy(cx))
            .accessibility_label(format!("Diff scope: {label}"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                scope_menu(menu, &owner, window, cx)
            })
    }

    fn render_repositories(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.repositories.len() < 2 {
            return None;
        }
        let owner = cx.entity().downgrade();
        let current = self
            .repositories
            .iter()
            .find(|(_, path)| !self.all_repositories && *path == self.worktree)
            .map_or_else(
                || match self.all_repositories {
                    true => "All repositories".into(),
                    false => "Repository".into(),
                },
                |(name, _)| name.clone(),
            );
        Some(
            Button::new("review-repository")
                .ghost()
                .xsmall()
                .h(px(24.))
                .max_w(px(192.))
                .label(current)
                .dropdown_caret(true)
                .disabled(self.is_busy(cx))
                .tooltip("Repository to review")
                .dropdown_menu(move |menu, _, cx| {
                    let menu = menu.accessibility_label("Repository");
                    let Some(view) = owner.upgrade() else {
                        return menu;
                    };
                    let view = view.read(cx);
                    let all = view.all_repositories;
                    let turns = !view.facts.turns.is_empty();
                    let every = owner.clone();
                    let menu = menu.item(
                        PopupMenuItem::new("All repositories")
                            .checked(all)
                            .disabled(!turns)
                            .on_click(move |_, _, cx| {
                                let _ = every.update(cx, |this, cx| this.show_all_repositories(cx));
                            }),
                    );
                    view.repositories.iter().fold(menu, |menu, (name, path)| {
                        let (owner, path) = (owner.clone(), path.clone());
                        menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(!all && path == view.worktree)
                                .on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.switch_repository(path.clone(), cx)
                                    });
                                }),
                        )
                    })
                }),
        )
    }

    /// `feature → main`, where the base opens the menu of branches.
    fn render_comparison(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A base that cannot be read keeps its menu: that is where another one is picked.
        if !matches!(self.shown.scope, DiffScope::Branch(_)) || matches!(self.phase, Phase::Loading)
        {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let head: SharedString = self
            .facts
            .branch
            .clone()
            .unwrap_or_else(|| "HEAD".into())
            .into();
        let base: SharedString = self
            .shown
            .base
            .clone()
            .unwrap_or_else(|| "HEAD".into())
            .into();
        let picker = Combobox::new(&self.base_picker.menu)
            .appearance(false)
            .h_auto()
            .p_0()
            .border_0()
            .menu_width(px(288.))
            .menu_max_h(px(256.))
            .search_placeholder("Search refs...")
            .empty(|_, cx| {
                div()
                    .py_4()
                    .text_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No matching refs.")
            })
            .render_trigger({
                let base = base.clone();
                move |trigger, _, cx| {
                    h_flex()
                        .id("review-base")
                        .test_support()
                        .min_w_0()
                        .h(px(24.))
                        .px_1p5()
                        .gap_1()
                        .rounded(cx.theme().radius)
                        .text_xs()
                        .text_color(muted)
                        .cursor_pointer()
                        .when(trigger.is_open(), |this| this.bg(cx.theme().accent))
                        .hover(|this| this.bg(cx.theme().accent))
                        .child(div().min_w_0().truncate().child(base.clone()))
                        .child(Icon::new(IconName::ChevronDown).size(px(14.)).flex_none())
                }
            });
        let wide = f32::from(self.header_w.get()) >= BOTH_REFS_W;
        Some(
            h_flex()
                .id("review-comparison")
                .aria_label(format!("Comparing {head} against {base}"))
                .min_w_0()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .map(|this| {
                    if wide {
                        this.child(div().min_w_0().max_w(px(192.)).truncate().child(head))
                            .child(
                                Icon::new(IconName::ArrowRight)
                                    .size(px(14.))
                                    .flex_none()
                                    .opacity(0.7),
                            )
                    } else {
                        this.child(div().flex_none().child("vs"))
                    }
                })
                .child(div().min_w_0().max_w(px(192.)).child(picker))
                .into_any_element(),
        )
    }

    /// What is less often needed: going back to a checkpoint, and the commit row.
    fn render_more(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity().downgrade();
        tool("review-more", Glyph::Ellipsis, "More").dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |menu, window, cx| {
                let Some(view) = owner.upgrade() else {
                    return menu;
                };
                let view = view.read(cx);
                let (shown, busy) = (view.git_actions, view.is_busy(cx));
                let checkpoints = view.facts.checkpoints.clone();
                let toggle = owner.clone();
                let menu = menu
                    .accessibility_label("More diff actions")
                    .item(git_actions_item(shown, toggle));
                // Every repository at once is only read.
                if checkpoints.is_empty() || busy || view.all_repositories {
                    return menu;
                }
                let owner = owner.clone();
                menu.submenu("Restore checkpoint", window, cx, move |menu, _, _| {
                    let now = perihelion_core::now_ms().max(0) as u64;
                    let menu = menu
                        .min_w(px(280.))
                        .max_h(px(320.))
                        .scrollable(true)
                        .accessibility_label("Restore checkpoint");
                    // The newest one is what a restore is mostly about.
                    checkpoints.iter().rev().fold(menu, |menu, checkpoint| {
                        let (owner, target) = (owner.clone(), checkpoint.clone());
                        menu.item(
                            PopupMenuItem::new(checkpoint_label(checkpoint, now)).on_click(
                                move |_, window, cx| {
                                    let target = target.clone();
                                    let _ = owner.update(cx, |this, cx| {
                                        this.confirm_restore_checkpoint(target, window, cx)
                                    });
                                },
                            ),
                        )
                    })
                })
            },
        )
    }

    fn render_layout_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.diff.read(cx).mode();
        h_flex()
            .id("review-mode")
            .role(gpui_kit::Role::Group)
            .aria_label("Diff layout")
            .flex_none()
            .p(px(2.))
            .rounded(cx.theme().radius)
            .bg(cx.theme().muted)
            .children(
                [
                    (
                        "review-mode-unified",
                        Glyph::Rows3,
                        "Stacked diff view",
                        DiffMode::Unified,
                    ),
                    (
                        "review-mode-split",
                        Glyph::Columns2,
                        "Split diff view",
                        DiffMode::Split,
                    ),
                ]
                .into_iter()
                .map(|(id, icon, label, choice)| {
                    let on = mode == choice;
                    tool(id, icon, label)
                        .xsmall()
                        .toggled(on)
                        .selected(on)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_diff_mode(choice, cx);
                            cx.emit(ReviewEvent::ViewChanged(ViewChange::Layout(choice)));
                        }))
                }),
            )
            .into_any_element()
    }

    pub(super) fn render_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_base_picker(window, cx);
        let muted = cx.theme().muted_foreground;
        let tests = self.test_file_count();
        let (additions, deletions) = self
            .changes
            .iter()
            .filter(|change| !(self.hide_tests && is_test_path(&change.path)))
            .fold((0, 0), |(a, d), change| {
                (
                    a + u64::from(change.additions),
                    d + u64::from(change.deletions),
                )
            });
        let sha = match &self.shown.scope {
            DiffScope::Commit { id, .. } => Some(short_id(id).to_string()),
            _ => None,
        };
        let has_files = !self.changes.is_empty();
        let collapsed = self.all_collapsed(cx);
        let roomy = f32::from(self.header_w.get()) >= NARROW_W;
        h_flex()
            .relative()
            .flex_none()
            .h(theme::layout::dock_tab_h())
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.measure_header(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .overflow_hidden()
                    .child(self.render_scope_menu(cx))
                    .children(sha.map(|sha| {
                        div()
                            .flex_none()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(muted)
                            .child(sha)
                    }))
                    .children(self.render_repositories(cx))
                    .children(self.render_comparison(cx)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_0p5()
                    .when(has_files && roomy, |this| {
                        this.child(diff_stat(additions, deletions, cx).mr_1())
                    })
                    .child(
                        tool("review-refresh", Glyph::RefreshCw, "Refresh diff")
                            .loading(self.refreshing)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .when(has_files, |this| {
                        this.child(
                            if collapsed {
                                tool("review-fold-all", Glyph::ChevronsUpDown, "Expand all files")
                            } else {
                                tool(
                                    "review-fold-all",
                                    Glyph::ChevronsDownUp,
                                    "Collapse all files",
                                )
                            }
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_all_files(cx))),
                        )
                    })
                    .when(roomy, |this| this.child(self.render_layout_switch(cx)))
                    .child(
                        tool(
                            "review-wrap",
                            Glyph::TextWrap,
                            if self.wrap {
                                "Disable line wrapping"
                            } else {
                                "Enable line wrapping"
                            },
                        )
                        .toggled(self.wrap)
                        .selected(self.wrap)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.wrap = !this.wrap;
                            cx.notify();
                        })),
                    )
                    .child(
                        tool(
                            "review-whitespace",
                            Glyph::Pilcrow,
                            if self.ignore_whitespace {
                                "Show whitespace changes"
                            } else {
                                "Hide whitespace changes"
                            },
                        )
                        .toggled(self.ignore_whitespace)
                        .selected(self.ignore_whitespace)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_ignore_whitespace(!this.ignore_whitespace, cx)
                        })),
                    )
                    .when(tests > 0, |this| {
                        this.child(
                            tool(
                                "review-hide-tests",
                                Glyph::FlaskConicalOff,
                                if self.hide_tests {
                                    format!("Show {}", hidden_tests(tests))
                                } else {
                                    "Hide test files".to_string()
                                },
                            )
                            .toggled(self.hide_tests)
                            .selected(self.hide_tests)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_hide_tests(!this.hide_tests, cx)
                            })),
                        )
                    })
                    .when(has_files, |this| {
                        this.child(
                            tool(
                                "review-tree",
                                Glyph::FolderTree,
                                if self.file_tree {
                                    "Hide file tree"
                                } else {
                                    "Show file tree"
                                },
                            )
                            .toggled(self.file_tree)
                            .selected(self.file_tree)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.file_tree = !this.file_tree;
                                let shown = ViewChange::FileTree(this.file_tree);
                                cx.emit(ReviewEvent::ViewChanged(shown));
                                cx.notify();
                            })),
                        )
                    })
                    .child(self.render_more(cx)),
            )
            .into_any_element()
    }

    /// Keeps the header's width, and draws again when it changed.
    fn measure_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (width, owner) = (self.header_w.clone(), cx.entity().downgrade());
        gpui_kit::canvas(
            move |bounds, _, cx| {
                if width.replace(bounds.size.width) != bounds.size.width {
                    cx.defer(move |cx| {
                        let _ = owner.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    fn render_centered(&self, content: impl IntoElement) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px_5()
            .child(content)
            .into_any_element()
    }

    pub(super) fn render_loading(&self, label: &'static str, cx: &mut Context<Self>) -> AnyElement {
        self.render_centered(
            v_flex().items_center().gap_3().child(Spinner::new()).child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            ),
        )
    }

    fn render_note(&self, note: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        self.render_centered(
            h_flex()
                .id("review-note")
                .test_support()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .text_center()
                .text_xs()
                .text_color(cx.theme().muted_foreground.opacity(0.8))
                .child(note),
        )
    }

    fn render_failure(
        &self,
        title: &'static str,
        message: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_centered(
            v_flex()
                .items_center()
                .gap_3()
                .max_w(px(420.))
                .child(div().text_sm().font_medium().child(title))
                .child(
                    div()
                        .text_xs()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(message),
                )
                .child(
                    Button::new("review-retry")
                        .small()
                        .label("Retry")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                ),
        )
    }

    /// Every file's diff under its header, or why there is none.
    fn render_diffs(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(message) = self.diff_error.clone() {
            return self.render_failure("Couldn't read this diff", message, cx);
        }
        if self.changes.is_empty() {
            return self.render_note("No net changes in this selection.", cx);
        }
        let tests = self.test_file_count();
        if self.hide_tests && tests == self.changes.len() {
            return self.render_note(
                h_flex()
                    .gap_2()
                    .child(hidden_tests(tests).replace("hidden test", "test") + " hidden")
                    .child(
                        Button::new("review-show-tests")
                            .link()
                            .xsmall()
                            .label("Show test files")
                            .on_click(cx.listener(|this, _, _, cx| this.set_hide_tests(false, cx))),
                    ),
                cx,
            );
        }
        if self.diff.read(cx).files().is_empty() {
            return self.render_note(
                if self.ignore_whitespace {
                    "Only whitespace changed."
                } else {
                    "No patch available for this selection."
                },
                cx,
            );
        }
        let owner = cx.entity().downgrade();
        let diff = Diff::new(&self.diff)
            .line_number(true)
            .soft_wrap(self.wrap)
            .span_highlights(self.find_highlights(cx))
            .render_header(move |file, window, cx| files::file_header(file, &owner, window, cx));
        self.with_comment_boxes(diff, cx).into_any_element()
    }

    /// The editor of the picked file, else the diffs, with the file tree beside them.
    fn render_body(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let editing = self
            .selected
            .as_deref()
            .filter(|path| self.editing_path(path));
        let main = match editing {
            Some(path) => v_flex()
                .size_full()
                .min_h_0()
                .child(self.render_edit_bar(path, cx))
                .child(div().flex_1().min_h_0().child(self.render_editor(cx)))
                .into_any_element(),
            None => v_flex()
                .size_full()
                .min_h_0()
                .children(self.render_find_bar(cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .child(self.render_diffs(cx)),
                )
                .into_any_element(),
        };
        if !self.file_tree || self.changes.is_empty() {
            return main;
        }
        let tree_w = (f32::from(self.header_w.get()) * TREE_SHARE).max(200.);
        h_resizable("review-panes")
            .child(
                resizable_panel()
                    .size_range(px(200.)..px(4000.))
                    .child(main),
            )
            .child(
                resizable_panel()
                    .size(px(tree_w))
                    .size_range(px(160.)..px(560.))
                    .child(self.render_tree(window, cx)),
            )
            .into_any_element()
    }
}

/// "1 hidden test file", "3 hidden test files".
fn hidden_tests(count: usize) -> String {
    format!(
        "{count} hidden test {}",
        if count == 1 { "file" } else { "files" }
    )
}

fn git_actions_item(shown: bool, owner: WeakEntity<ReviewView>) -> PopupMenuItem {
    PopupMenuItem::new("Git actions")
        .checked(shown)
        .on_click(move |_, _, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.set_git_actions(!shown, cx);
                cx.emit(ReviewEvent::ShowGitActions(!shown));
            });
        })
}

/// A menu row with a quiet note at its end.
fn noted_item(
    text: impl Into<SharedString>,
    notes: Vec<SharedString>,
    mono_last: bool,
) -> PopupMenuItem {
    let text = text.into();
    let label = std::iter::once(&text)
        .chain(&notes)
        .map(|part| part.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    PopupMenuItem::element(move |_, cx| {
        let last = notes.len().saturating_sub(1);
        h_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(div().flex_1().min_w_0().truncate().child(text.clone()))
            .children(notes.iter().enumerate().map(|(ix, note)| {
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .when(mono_last && ix == last, |this| {
                        this.font_family(cx.theme().mono_font_family.clone())
                    })
                    .child(note.clone())
            }))
    })
    .accessibility_label(label)
}

fn scope_menu(
    menu: PopupMenu,
    owner: &WeakEntity<ReviewView>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = owner.upgrade() else {
        return menu;
    };
    let view = view.read(cx);
    let current = view.shown.scope.clone();
    let turns = view.facts.turns.clone();
    let (commits, truncated) = (view.facts.commits.clone(), view.facts.commits_truncated);
    // The base picked before stays when "Changes" is picked again.
    let base = view.base_picker.picked.clone();
    let pick = |scope: DiffScope| {
        let owner = owner.clone();
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = owner.update(cx, |this, cx| this.pick_scope(scope.clone(), cx));
        }
    };
    let mut menu = menu
        .min_w(px(180.))
        .accessibility_label("Diff scope")
        .item(
            PopupMenuItem::new("Changes")
                .checked(matches!(current, DiffScope::Branch(_)))
                .on_click(pick(DiffScope::Branch(base))),
        )
        .item(
            PopupMenuItem::new("Uncommitted")
                .checked(current == DiffScope::Uncommitted)
                .on_click(pick(DiffScope::Uncommitted)),
        );
    if !turns.is_empty() {
        menu = menu.item(
            PopupMenuItem::new("Latest turn")
                .checked(current == DiffScope::LatestTurn)
                .on_click(pick(DiffScope::LatestTurn)),
        );
        let (owner, current) = (owner.clone(), current.clone());
        menu = menu.submenu("Turn", window, cx, move |menu, _, _| {
            let menu = menu
                .min_w(px(180.))
                .max_h(px(320.))
                .scrollable(true)
                .accessibility_label("Turn");
            turns.iter().rev().fold(menu, |menu, turn| {
                let (owner, scope) = (owner.clone(), DiffScope::Turn(turn.number));
                let time = crate::workspace::local_clock(turn.started_at as i64);
                menu.item(
                    noted_item(scope.label(), vec![time.into()], false)
                        .checked(current == scope)
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| this.pick_scope(scope.clone(), cx));
                        }),
                )
            })
        });
    }
    let owner = owner.clone();
    menu.submenu("Commits", window, cx, move |menu, _, _| {
        let now = perihelion_core::now_ms().max(0) as u64;
        let menu = menu
            .min_w(px(384.))
            .max_w(px(480.))
            .max_h(px(320.))
            .scrollable(true)
            .accessibility_label("Commits");
        if commits.is_empty() {
            return menu.item(PopupMenuItem::new("No commits on this branch.").disabled(true));
        }
        let menu = commits.iter().fold(menu, |menu, commit| {
            let scope = DiffScope::Commit {
                id: commit.id.clone(),
                subject: commit.subject.clone(),
            };
            let owner = owner.clone();
            menu.item(
                noted_item(
                    commit.subject.clone(),
                    vec![
                        relative_age(now, commit.committed_at_ms).into(),
                        short_id(&commit.id).to_string().into(),
                    ],
                    true,
                )
                .checked(current == scope)
                .on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.pick_scope(scope.clone(), cx));
                }),
            )
        });
        if !truncated {
            return menu;
        }
        menu.item(
            PopupMenuItem::new(format!("Showing latest {} commits", commits.len())).disabled(true),
        )
    })
}

impl Render for ReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let body = match &self.phase {
            Phase::Loading => self.render_loading("Loading diff\u{2026}", cx),
            Phase::Failed(message) => {
                self.render_failure("Couldn't read the changes", message.clone(), cx)
            }
            Phase::Ready => self.render_body(window, cx),
        };
        let (owner, git_actions) = (cx.entity().downgrade(), self.git_actions);
        v_flex()
            .id("review")
            .key_context("PerihelionReview")
            .on_action(cx.listener(Self::open_find))
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .id("review-header")
                    .test_support()
                    .flex_none()
                    .child(self.render_header(window, cx))
                    .context_menu(move |menu, _, _| {
                        menu.item(git_actions_item(git_actions, owner.clone()))
                    }),
            )
            .children(self.action_error.clone().map(|error| {
                let error = self.in_repository(error);
                div()
                    .id("review-error")
                    .test_support()
                    .flex_none()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(palette.removed)
                    .child(error)
            }))
            .children(self.render_compare_strip(cx))
            .children(self.render_detached_box(cx))
            .child(
                div()
                    .id("review-body")
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.files_focus)
                    .on_key_down(cx.listener(Self::on_files_key))
                    .child(body),
            )
            .when(
                // A running step keeps its Cancel button on screen and a finished one
                // its result, even once nothing is left to commit.
                !self.all_repositories
                    && (self.git_actions || self.committing || self.commit_status.is_some()),
                |this| this.child(self.render_commit_bar(cx)),
            )
    }
}

//! The line under the composer: where the chat works, the branch it starts
//! from, and the permissions of a chat not started yet.

use std::cell::Cell;
use std::path::Path;

use super::*;
use crate::find_bar::menu_search;
use crate::menus;
use gpui_kit::component::{popover::Popover, switch::Switch, tooltip::Tooltip};
use gpui_kit::{
    AvailableSpace, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, KeyDownEvent,
    LayoutId, Style, relative, size,
};

/// How much more room the labels need to come back than they needed to go, so
/// that they do not flap at the edge.
const HYSTERESIS: f32 = 16.;
const HEIGHT: f32 = 28.;
const FROM_REMOTE_HELP: &str = "Uses the latest commit of the base branch\u{2019}s tracked remote branch, even if its name differs. Otherwise uses the same-named branch on origin. Uses your local branch if that remote branch is missing.";

/// Which of the two menus is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::workspace) enum StripMenu {
    Workspace,
    Branch,
}

/// A line of an open menu.
#[derive(Clone, PartialEq, Debug)]
enum Row {
    Current,
    NewWorktree,
    Previous(String, Option<String>),
    Ref(BranchInfo),
    Create(String),
}

pub(in crate::workspace) struct Strip {
    /// Chats whose worktree is being made, how to stop it, and the project
    /// folder held meanwhile.
    pub(in crate::workspace) making:
        HashMap<ThreadId, (std::sync::Arc<std::sync::atomic::AtomicBool>, PathBuf)>,
    pub(in crate::workspace) menu: Option<StripMenu>,
    highlight: usize,
    search: Entity<InputState>,
    focus: gpui_kit::FocusHandle,
    /// The default branch, and the branches other worktrees have.
    marks: (Option<String>, Vec<String>),
    previous: Option<(String, Option<String>)>,
    compact: Rc<Cell<bool>>,
    _searched: Subscription,
}

impl Strip {
    pub(in crate::workspace) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search refs..."));
        let searched = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.strip.highlight = 0;
                cx.notify();
            }
        });
        Self {
            making: HashMap::new(),
            menu: None,
            highlight: 0,
            search,
            focus: cx.focus_handle(),
            marks: Default::default(),
            previous: None,
            compact: Rc::default(),
            _searched: searched,
        }
    }
}

/// Whether the labels give way to their icons.
fn compact(was: bool, needed: f32, available: f32) -> bool {
    if was {
        needed > available - HYSTERESIS
    } else {
        needed > available
    }
}

/// What the branch control reads.
fn branch_label(choice: &WorkspaceChoice, current: Option<&str>) -> String {
    match choice {
        WorkspaceChoice::NewWorktree {
            base: Some(base),
            from_origin,
        } if *from_origin && !base.starts_with("origin/") => format!("From {base} (remote)"),
        WorkspaceChoice::NewWorktree {
            base: Some(base), ..
        } => format!("From {base}"),
        WorkspaceChoice::NewWorktree { base: None, .. } => "Select ref".into(),
        _ => current.unwrap_or("Select ref").into(),
    }
}

/// What a pinned workspace reads.
fn locked_label(choice: &WorkspaceChoice) -> String {
    match choice {
        WorkspaceChoice::Existing { path, .. } => Path::new(path).file_name().map_or_else(
            || "Worktree".into(),
            |name| name.to_string_lossy().into_owned(),
        ),
        WorkspaceChoice::NewWorktree { .. } => "New worktree".into(),
        WorkspaceChoice::Current => "Local checkout".into(),
    }
}

/// The name a typed query would give a new branch.
fn ref_name(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join("-")
}

/// The branches `query` finds, the current and the default one first, and
/// the offer to create it when nothing has that exact name.
fn refs(branches: &[BranchInfo], default: Option<&str>, query: &str, create: bool) -> Vec<Row> {
    // Matched without case; a new branch keeps the case typed.
    let name = ref_name(query);
    let query = query.trim().to_lowercase();
    let spaced = ref_name(&query);
    let mut found: Vec<&BranchInfo> = branches
        .iter()
        .filter(|b| {
            let branch = b.name.to_lowercase();
            branch.contains(&query) || branch.contains(&spaced)
        })
        .collect();
    found.sort_by_key(|b| (!b.is_current, default != Some(b.name.as_str())));
    let mut rows: Vec<Row> = found.into_iter().cloned().map(Row::Ref).collect();
    if create && !name.is_empty() && !branches.iter().any(|b| b.name.to_lowercase() == spaced) {
        rows.push(Row::Create(name));
    }
    rows
}

impl Workspace {
    /// Whether the line shows: always for a chat not started, and after that
    /// for a Git project when Settings keeps it.
    pub(in crate::workspace) fn strip_shown(&self, open: &OpenThread) -> bool {
        self.is_blank(open) || (self.settings.composer_context && open.repository == Some(true))
    }

    /// The permissions of a chat not started yet show on the line.
    pub(in crate::workspace) fn strip_has_permissions(&self) -> bool {
        self.open.as_ref().is_some_and(|open| self.is_blank(open))
    }

    /// Whether this chat can have a worktree at all.
    fn offers_worktrees(&self, open: &OpenThread) -> bool {
        // A waiting chat keeps the choice when the folder stops being a
        // repository, so the project folder can be picked instead.
        (!open.branches.is_empty() || matches!(open.workspace, WorkspaceChoice::NewWorktree { .. }))
            && !self.engine.is_scratch_project(&open.project)
    }

    /// Whether the workspace can still change.
    fn workspace_open_to_change(&self, open: &OpenThread) -> bool {
        self.is_blank(open) && !open.workspace_locked && self.several_models().is_none()
    }

    /// Opens or closes a menu of the line, from a click or its shortcut.
    /// Naming the base of a new worktree touches no folder, so only a switch
    /// waits for one.
    fn branch_blocked(&self, open: &OpenThread, cx: &mut Context<Self>) -> bool {
        !matches!(open.workspace, WorkspaceChoice::NewWorktree { .. })
            && self.git_step_blocked(open, cx)
    }

    pub(in crate::workspace) fn toggle_strip_menu(
        &mut self,
        menu: StripMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.covered(cx) || self.panel != Panel::Chat {
            return;
        }
        let Some(open) = &self.open else { return };
        let usable = self.strip_shown(open)
            && match menu {
                StripMenu::Workspace => {
                    self.workspace_open_to_change(open) && self.offers_worktrees(open)
                }
                StripMenu::Branch => !open.branches.is_empty() && !self.branch_blocked(open, cx),
            };
        if self.strip.menu == Some(menu) || !usable {
            self.close_strip_menu(window, cx);
            return;
        }
        let (thread_id, project_id) = (open.thread.id.clone(), open.project.id.clone());
        let current = open.thread.worktree_path.clone();
        self.uncover_chat(window, cx);
        self.close_composer_menus(window, cx);
        self.strip.menu = Some(menu);
        self.strip.highlight = 0;
        match menu {
            StripMenu::Workspace => {
                self.strip.previous = self
                    .engine
                    .previous_worktree(&project_id, current.as_deref())
                    .unwrap_or_default();
                self.strip.focus.focus(window, cx);
            }
            StripMenu::Branch => {
                self.strip.search.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                    state.focus(window, cx);
                });
                let engine = self.engine.clone();
                cx.spawn(async move |this, cx| {
                    let marks = cx
                        .background_spawn(async move { engine.branch_marks(&thread_id) })
                        .await
                        .unwrap_or_default();
                    let _ = this.update(cx, |this, cx| {
                        this.strip.marks = marks;
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    pub(in crate::workspace) fn close_strip_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.strip.menu.take().is_some() {
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
        }
    }

    fn strip_rows(&self, menu: StripMenu, open: &OpenThread, cx: &App) -> Vec<Row> {
        match menu {
            StripMenu::Workspace => {
                let mut rows = vec![Row::Current, Row::NewWorktree];
                if let Some((path, branch)) = &self.strip.previous {
                    rows.push(Row::Previous(path.clone(), branch.clone()));
                }
                rows
            }
            StripMenu::Branch => refs(
                &open.branches,
                self.strip.marks.0.as_deref(),
                &self.strip.search.read(cx).value(),
                !matches!(open.workspace, WorkspaceChoice::NewWorktree { .. }),
            ),
        }
    }

    fn pick_strip_row(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let choice = open.workspace.clone();
        let blank = self.is_blank(open);
        self.close_strip_menu(window, cx);
        match row {
            Row::Current => {
                // A worktree already picked stays picked.
                if matches!(choice, WorkspaceChoice::NewWorktree { .. }) {
                    self.choose_workspace(WorkspaceChoice::Current, window, cx);
                }
            }
            Row::NewWorktree => {
                if !matches!(choice, WorkspaceChoice::NewWorktree { .. }) {
                    let project = self.open.as_ref().map(|open| open.project.id.clone());
                    let from_origin = project
                        .is_some_and(|id| self.engine.start_from_remote(&id).unwrap_or(false));
                    let choice = WorkspaceChoice::NewWorktree {
                        base: None,
                        from_origin,
                    };
                    self.choose_workspace(choice, window, cx);
                }
            }
            Row::Previous(path, branch) => {
                self.choose_workspace(WorkspaceChoice::Existing { path, branch }, window, cx)
            }
            Row::Ref(found) => match choice {
                WorkspaceChoice::NewWorktree { from_origin, .. } if blank => {
                    let choice = WorkspaceChoice::NewWorktree {
                        base: Some(found.name),
                        from_origin,
                    };
                    self.choose_workspace(choice, window, cx);
                }
                _ if found.is_current => {}
                _ if blank => {
                    let in_use = self.terminal_folders();
                    self.change_workspace(
                        "Couldn't switch branch",
                        move |engine, id| engine.pick_branch(id, &found.name, &in_use),
                        window,
                        cx,
                    )
                }
                // A started chat stays where it is, as the details card does.
                _ => self.checkout(found.name, cx),
            },
            Row::Create(name) => self.change_workspace(
                "Couldn't create the branch",
                move |engine, id| engine.create_branch(id, &name, None).map(|_| Vec::new()),
                window,
                cx,
            ),
        }
    }

    fn strip_key(
        &mut self,
        menu: StripMenu,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let rows = self.strip_rows(menu, open, cx);
        let last = rows.len().saturating_sub(1);
        match key {
            "up" => self.strip.highlight = self.strip.highlight.min(last).saturating_sub(1),
            "down" => self.strip.highlight = (self.strip.highlight + 1).min(last),
            "enter" => {
                if let Some(row) = rows.into_iter().nth(self.strip.highlight.min(last)) {
                    self.pick_strip_row(row, window, cx);
                }
            }
            "escape" => self.close_strip_menu(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_strip_row(
        &self,
        ix: usize,
        row: Row,
        choice: &WorkspaceChoice,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let existing = matches!(choice, WorkspaceChoice::Existing { .. });
        let (icon, label, detail, checked): (Option<IconName>, String, Vec<&str>, bool) = match &row
        {
            Row::Current => (
                Some(if existing {
                    IconName::FolderGit
                } else {
                    IconName::Folder
                }),
                if existing {
                    "Current worktree".into()
                } else {
                    "Current checkout".into()
                },
                Vec::new(),
                !matches!(choice, WorkspaceChoice::NewWorktree { .. }),
            ),
            Row::NewWorktree => (
                Some(IconName::FolderGit2),
                "New worktree".into(),
                Vec::new(),
                matches!(choice, WorkspaceChoice::NewWorktree { .. }),
            ),
            Row::Previous(_, branch) => (
                Some(IconName::Clock),
                "Previous worktree".into(),
                branch.as_deref().into_iter().collect(),
                false,
            ),
            Row::Ref(found) => {
                let (default, held) = &self.strip.marks;
                let mut marks = Vec::new();
                if found.is_current {
                    marks.push("current");
                } else if held.contains(&found.name) {
                    marks.push("worktree");
                }
                if found.is_remote {
                    marks.push("remote");
                }
                if default.as_deref() == Some(found.name.as_str()) {
                    marks.push("default");
                }
                let checked = match choice {
                    WorkspaceChoice::NewWorktree { base, .. } => {
                        base.as_deref() == Some(found.name.as_str())
                    }
                    _ => found.is_current,
                };
                (None, found.name.clone(), marks, checked)
            }
            Row::Create(name) => (
                None,
                format!("Create new ref \"{name}\""),
                Vec::new(),
                false,
            ),
        };
        let below = matches!(row, Row::Previous(..));
        let name = h_flex()
            .flex_1()
            .min_w_0()
            .gap_1p5()
            .when(below, |name| name.flex_col().items_start().gap_0())
            .child(div().min_w_0().max_w_full().truncate().child(label.clone()))
            .children(detail.iter().map(|mark| {
                div()
                    .flex_none()
                    .max_w_full()
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(mark.to_string())
            }));
        let named = match &row {
            Row::Ref(found) => Some(found.name.clone()),
            _ => None,
        };
        let line =
            h_flex()
                .id(SharedString::from(format!("strip-row-{ix}")))
                .test_support()
                .role(gpui_kit::Role::ListBoxOption)
                .aria_label(if detail.is_empty() {
                    label
                } else {
                    format!("{label}, {}", detail.join(", "))
                })
                .aria_selected(checked)
                .w_full()
                .min_h(px(HEIGHT))
                .flex_none()
                .px_2()
                .gap_2()
                .rounded(cx.theme().radius)
                .text_sm()
                .cursor_pointer()
                .when(ix == self.strip.highlight, |line| {
                    line.bg(cx.theme().accent)
                })
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    if *over {
                        this.strip.highlight = ix;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_strip_row(row.clone(), window, cx)
                }))
                .children(icon.map(|icon| Icon::new(icon).size(px(14.)).text_color(muted)))
                .child(name)
                .when(checked, |line| {
                    line.child(Icon::new(IconName::Check).size(px(14.)))
                });
        let id = SharedString::from(format!("strip-ref-{ix}"));
        menus::copies_on_right_click(id, "Copy branch name", named, line)
    }

    fn render_strip_menu(
        &self,
        menu: StripMenu,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let rows = self.strip_rows(menu, open, cx);
        let empty = rows.is_empty();
        let rows: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(ix, row)| self.render_strip_row(ix, row, &open.workspace, cx))
            .collect();
        let origin = match (&open.workspace, menu) {
            (WorkspaceChoice::NewWorktree { base, from_origin }, StripMenu::Branch)
                if self.is_blank(open) =>
            {
                Some((base.clone(), *from_origin))
            }
            _ => None,
        };
        v_flex()
            .id(match menu {
                StripMenu::Workspace => "workspace-menu",
                StripMenu::Branch => "branch-menu",
            })
            .test_support()
            .role(gpui_kit::Role::ListBox)
            .aria_label(match menu {
                StripMenu::Workspace => "Workspace",
                StripMenu::Branch => "Refs",
            })
            .track_focus(&self.strip.focus)
            .w(px(match menu {
                StripMenu::Workspace => 240.,
                StripMenu::Branch => 320.,
            }))
            .gap_1()
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.strip_key(menu, &event.keystroke.key, window, cx)
            }))
            .child(match menu {
                StripMenu::Workspace => div()
                    .px_2()
                    .pt_1()
                    .text_xs()
                    .font_medium()
                    .text_color(muted)
                    .child("Workspace")
                    .into_any_element(),
                StripMenu::Branch => menu_search(&self.strip.search, cx)
                    .px_2()
                    .pt_1p5()
                    .into_any_element(),
            })
            .child(
                v_flex()
                    .id("strip-rows")
                    .max_h(px(224.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |list| {
                        list.child(
                            div()
                                .py_3()
                                .text_center()
                                .text_sm()
                                .text_color(muted)
                                .child("No refs found."),
                        )
                    }),
            )
            .children(origin.map(|(base, from_origin)| {
                h_flex()
                    .id("start-from-remote-row")
                    .justify_between()
                    .gap_3()
                    .px_2()
                    .py_1p5()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(muted)
                    .tooltip(|window, cx| Tooltip::new(FROM_REMOTE_HELP).build(window, cx))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .font_medium()
                            .child(Icon::new(IconName::RefreshCw).size(px(12.)))
                            .child("Start from remote"),
                    )
                    .child(
                        Switch::new("start-from-remote")
                            .small()
                            .checked(from_origin)
                            .accessibility_label("Start worktree from remote")
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                let choice = WorkspaceChoice::NewWorktree {
                                    base: base.clone(),
                                    from_origin: *checked,
                                };
                                this.choose_workspace(choice, window, cx);
                            })),
                    )
            }))
            .into_any_element()
    }

    /// A control of the line: an icon with a label that gives way on a narrow
    /// window. Without `menu` it only tells.
    fn strip_control(
        &self,
        (id, icon): (&'static str, IconName),
        label: String,
        said: String,
        tip: String,
        labelled: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let muted = cx.theme().muted_foreground;
        Button::new(id)
            .custom(timeline::quiet(cx))
            .small()
            .h(px(HEIGHT))
            .px_2()
            .accessibility_label(said)
            .tooltip(tip)
            .child(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(icon).size(px(14.)))
                    .when(labelled, |row| {
                        row.child(div().max_w(px(240.)).truncate().child(label))
                    }),
            )
    }

    fn strip_popover(
        &self,
        menu: StripMenu,
        anchor: gpui_kit::Anchor,
        trigger: Button,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = self.strip.menu == Some(menu);
        Popover::new(match menu {
            StripMenu::Workspace => "workspace-popover",
            StripMenu::Branch => "branch-popover",
        })
        .anchor(anchor)
        .open(shown)
        .on_open_change(cx.listener(move |this, open: &bool, window, cx| {
            if *open != (this.strip.menu == Some(menu)) {
                this.toggle_strip_menu(menu, window, cx);
            }
        }))
        .track_focus(&self.strip.focus)
        .trigger(trigger)
        .p_1()
        .when(shown, |popover| {
            popover.child(self.render_strip_menu(menu, open, cx))
        })
        .into_any_element()
    }

    fn strip_form(&self, open: &OpenThread, labelled: bool, cx: &mut Context<Self>) -> AnyElement {
        let choice = &open.workspace;
        let blank = self.is_blank(open);
        let workspace = self.offers_worktrees(open).then(|| {
            let several = self.several_models().is_some();
            let existing = matches!(choice, WorkspaceChoice::Existing { .. });
            let icon = match choice {
                _ if several => IconName::FolderGit2,
                WorkspaceChoice::NewWorktree { .. } => IconName::FolderGit2,
                WorkspaceChoice::Existing { .. } => IconName::FolderGit,
                WorkspaceChoice::Current => IconName::Folder,
            };
            let changes = self.workspace_open_to_change(open);
            let label = match choice {
                _ if several => "New worktree".into(),
                _ if !changes => locked_label(choice),
                WorkspaceChoice::NewWorktree { .. } => "New worktree".into(),
                _ if existing => "Current worktree".into(),
                _ => "Current checkout".into(),
            };
            let tip = match choice {
                _ if several => "Each model starts in its own worktree.".into(),
                WorkspaceChoice::Existing { path, .. } => path.clone(),
                _ => label.clone(),
            };
            let trigger = self.strip_control(
                ("strip-workspace", icon),
                label.clone(),
                format!("Workspace: {label}"),
                tip,
                labelled,
                cx,
            );
            let control = if changes {
                self.strip_popover(
                    StripMenu::Workspace,
                    gpui_kit::Anchor::BottomLeft,
                    trigger,
                    open,
                    cx,
                )
            } else {
                trigger.into_any_element()
            };
            let path = match choice {
                _ if several => None,
                WorkspaceChoice::NewWorktree { .. } => None,
                WorkspaceChoice::Existing { path, .. } => Some(path.clone()),
                WorkspaceChoice::Current => Some(open.project.root_path.clone()),
            };
            menus::copies_on_right_click("strip-workspace-line", "Copy full path", path, control)
        });
        let branch = (!open.branches.is_empty()).then(|| {
            let current = open.branches.iter().find(|b| b.is_current);
            let label = branch_label(choice, current.map(|b| b.name.as_str()));
            let chosen = match choice {
                WorkspaceChoice::NewWorktree { base, .. } => base.clone(),
                WorkspaceChoice::Existing { branch, .. } => branch.clone(),
                WorkspaceChoice::Current => None,
            };
            let named = chosen.or_else(|| current.map(|b| b.name.clone()));
            let trigger = self
                .strip_control(
                    ("strip-branch", IconName::GitBranch),
                    label.clone(),
                    format!("Branch: {label}"),
                    label,
                    labelled,
                    cx,
                )
                .disabled(self.branch_blocked(open, cx));
            let control = self.strip_popover(
                StripMenu::Branch,
                gpui_kit::Anchor::BottomRight,
                trigger,
                open,
                cx,
            );
            menus::copies_on_right_click("strip-branch-line", "Copy branch name", named, control)
        });
        h_flex()
            .w_full()
            .gap_1()
            .children(workspace)
            .child(div().flex_1())
            .children(branch)
            .when(blank && self.has_usable_agent(), |row| {
                row.child(self.permission_chip(labelled, cx))
            })
            .into_any_element()
    }

    /// The line itself, when it shows.
    pub(in crate::workspace) fn render_context_strip(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.strip_shown(open) {
            return None;
        }
        let strip = Adaptive {
            full: self.strip_form(open, true, cx),
            small: self.strip_form(open, false, cx),
            compact: self.strip.compact.clone(),
        };
        Some(
            div()
                .id("context-strip")
                .test_support()
                .w_full()
                .px_2()
                .child(strip)
                .into_any_element(),
        )
    }

    /// The two shortcuts of the line's menus.
    pub(in crate::workspace) fn strip_actions(
        &self,
        root: gpui_kit::Stateful<gpui_kit::Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        root.on_action(cx.listener(|this, _: &OpenWorkspaceMenu, window, cx| {
            this.toggle_strip_menu(StripMenu::Workspace, window, cx)
        }))
        .on_action(cx.listener(|this, _: &OpenBranchMenu, window, cx| {
            this.toggle_strip_menu(StripMenu::Branch, window, cx)
        }))
        .on_action(cx.listener(|this, _: &PreviousWorktree, window, cx| {
            this.use_previous_worktree(window, cx)
        }))
    }

    /// The menu's "Previous worktree" without opening it, for a chat not started.
    fn use_previous_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if !self.workspace_open_to_change(open) || !self.offers_worktrees(open) {
            return;
        }
        let current = open.thread.worktree_path.as_deref();
        if let Ok(Some((path, branch))) = self.engine.previous_worktree(&open.project.id, current) {
            self.close_strip_menu(window, cx);
            self.choose_workspace(WorkspaceChoice::Existing { path, branch }, window, cx);
        }
    }
}

/// `full` while it fits, else `small`, with [`HYSTERESIS`] between the two.
struct Adaptive {
    full: AnyElement,
    small: AnyElement,
    compact: Rc<Cell<bool>>,
}

impl Element for Adaptive {
    type RequestLayoutState = ();
    /// Whether the small form shows.
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(relative(1.).into(), px(HEIGHT).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let natural = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let needed = self.full.layout_as_root(natural, window, cx).width;
        let small = compact(
            self.compact.get(),
            f32::from(needed),
            f32::from(bounds.size.width),
        );
        self.compact.set(small);
        let form = if small {
            &mut self.small
        } else {
            &mut self.full
        };
        let space = size(
            AvailableSpace::Definite(bounds.size.width),
            AvailableSpace::MaxContent,
        );
        form.layout_as_root(space, window, cx);
        form.prepaint_at(bounds.origin, window, cx);
        small
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        small: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *small {
            self.small.paint(window, cx);
        } else {
            self.full.paint(window, cx);
        }
    }
}

#[cfg(test)]
#[path = "context_strip_tests.rs"]
mod tests;

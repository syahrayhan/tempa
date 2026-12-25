//! The sidebar: every chat as a card, newest first, with quiet sections for
//! chats that are working, snoozed, settled or archived.

use std::cmp::Reverse;
use tempa_engine::LocalCommits;

use gpui_kit::KeyDownEvent;

use tempa_engine::SidebarList;

use super::header::icon_button;
use super::render::context_menu;
use super::*;

/// Settled chats listed before "Show more".
pub(super) const SETTLED_PAGE: usize = 10;

/// Which part of the sidebar a chat is listed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Pinned,
    Active,
    Working,
    Snoozed,
    Settled,
}

impl Section {
    /// The list chats can be dragged into, if this section is one.
    pub(super) fn list(self) -> Option<SidebarList> {
        match self {
            Self::Pinned => Some(SidebarList::Pinned),
            Self::Active => Some(SidebarList::Active),
            Self::Settled => Some(SidebarList::Settled),
            Self::Working | Self::Snoozed => None,
        }
    }
}

/// What decides a chat's [`Section`], besides its status.
#[derive(Clone, Copy, Default)]
pub(super) struct ThreadFlags {
    pub(super) pinned: bool,
    pub(super) snoozed: bool,
    /// Put away, and in no other section that explains why it is out of sight.
    pub(super) settled: bool,
    /// Set to never settle by itself.
    pub(super) keep_active: bool,
    /// Works or waits for the user, so it can't be settled.
    pub(super) busy: bool,
    /// Waits for the user's approval, so it can't be snoozed.
    pub(super) approval: bool,
    pub(super) confirm_archive: bool,
    pub(super) confirm_delete: bool,
    /// A chat without a project.
    pub(super) scratch: bool,
}

/// `collect_working` moves running chats out of the way of the ones that wait
/// for the user. A chat that needs a decision always stays in sight.
pub(super) fn section_of(
    status: ThreadStatus,
    flags: ThreadFlags,
    collect_working: bool,
) -> Section {
    if flags.snoozed && status != ThreadStatus::NeedsApproval {
        Section::Snoozed
    } else if flags.pinned {
        Section::Pinned
    } else if flags.settled {
        Section::Settled
    } else if collect_working && status == ThreadStatus::Running {
        Section::Working
    } else {
        Section::Active
    }
}

/// How a chat is drawn in the list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    /// Project, title and branch on lines of their own.
    Card,
    /// One line, for sections that are out of the way.
    Slim,
    /// One line below its project's folder.
    Folder,
}

/// The mark in a row's top right corner; without one the row shows its age.
struct RowStatus {
    label: SharedString,
    icon: IconName,
    color: gpui_kit::Hsla,
}

/// What removing a chat's worktree does to commits that are only there.
pub(super) struct CommitsNote {
    pub(super) text: String,
    /// They go with it, or nobody knows: asked even with the question off.
    pub(super) lost: bool,
}

/// What to say about the commits that removing `id`'s worktree leaves only on
/// a local branch, or loses. Blocking: it runs git.
pub(super) fn local_only_note(engine: &Engine, id: &ThreadId) -> Option<CommitsNote> {
    let commits = match engine.local_only_commits(id) {
        Ok(commits) => commits?,
        Err(error) => {
            log::warn!("couldn't check the commits of {id}: {error}");
            return Some(CommitsNote {
                text: "Tempa could not check whether the worktree holds commits that are \
                       nowhere else."
                    .to_owned(),
                lost: true,
            });
        }
    };
    let lost = matches!(commits, LocalCommits::Lost { .. });
    let text = match commits {
        LocalCommits::OnBranch(branch) => {
            format!("Some commits are not pushed: they stay only on the local branch {branch}.")
        }
        LocalCommits::Lost { count, head } => {
            let commits = if count == 1 {
                "commit is"
            } else {
                "commits are"
            };
            format!(
                "{count} {commits} on no branch (at {head}) and will be lost if the worktree goes."
            )
        }
    };
    Some(CommitsNote { text, lost })
}

/// How long a turn has been going: `41s`, `12m`, `1h 5m`.
fn working_label(elapsed_ms: i64) -> String {
    let seconds = elapsed_ms.max(0) / 1000;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

type Listed<'a> = (&'a Thread, &'a Project);

fn rows<'a>(
    chats: Vec<Listed<'a>>,
    section: &'static str,
    kind: RowKind,
) -> impl Iterator<Item = Entry<'a>> {
    chats
        .into_iter()
        .map(move |chat| Entry::Row(chat, section, kind))
}

/// The element id of a chat's row.
fn thread_key(section: &str, id: &ThreadId) -> SharedString {
    format!("{section}-{id}").into()
}

fn folder_key(id: &ProjectId) -> SharedString {
    format!("project-toggle-{id}").into()
}

/// A line of the list the keyboard can stop at, with its element id.
enum Target {
    Thread(SharedString, ThreadId),
    Section(SharedString, &'static str),
    Folder(SharedString, ProjectId),
}

impl Target {
    fn key(&self) -> &SharedString {
        match self {
            Self::Thread(key, _) | Self::Section(key, _) | Self::Folder(key, _) => key,
        }
    }
}

/// One line of the sidebar's list.
enum Entry<'a> {
    /// A chat, with the prefix of its element ids.
    Row(Listed<'a>, &'static str, RowKind),
    /// A section's id, name, size and whether it is open.
    Header(&'static str, &'static str, usize, bool),
    /// A project's folder, and whether it is collapsed.
    Folder(&'a ProjectEntry, bool),
    Empty(&'static str),
    /// Where to drop into an empty list.
    Zone(SidebarList, &'static str),
    /// More settled chats to show.
    ShowMore,
    Archived(&'a Project, &'a Thread),
}

impl Workspace {
    pub(super) fn thread_flags(&self, thread: &Thread) -> ThreadFlags {
        let listed = |ids: &[String]| ids.iter().any(|id| id == thread.id.as_str());
        let keep_active = listed(&self.settings.keep_active);
        let pinned = listed(&self.settings.pinned_threads);
        let snoozed = listed(&self.settings.snoozed_threads);
        ThreadFlags {
            keep_active,
            pinned,
            snoozed,
            settled: !pinned
                && !snoozed
                && tempa_engine::is_settled(
                    thread,
                    self.settings.settle_marks.get(thread.id.as_str()).copied(),
                    if keep_active {
                        0
                    } else {
                        self.settings.auto_settle_days
                    },
                    now_ms(),
                ),
            busy: matches!(
                thread.status,
                ThreadStatus::Running | ThreadStatus::NeedsApproval
            ),
            approval: thread.status == ThreadStatus::NeedsApproval,
            confirm_archive: self.settings.confirm_archive,
            confirm_delete: self.settings.confirm_delete,
            scratch: self
                .projects
                .iter()
                .any(|entry| entry.scratch && entry.project.id == thread.project_id),
        }
    }

    /// Whether the user snoozed `thread` out of the main lists.
    pub(super) fn is_snoozed(&self, thread: &Thread) -> bool {
        self.thread_flags(thread).snoozed
    }

    pub(super) fn new_chat_button(&self, cx: &mut Context<Self>) -> Button {
        icon_button("new-chat", IconName::SquarePen)
            .accessibility_label("New chat")
            .tooltip_with_action(
                "New chat (Shift+click: in the current project)",
                &NewChat,
                Some(KEY_CONTEXT),
            )
            .on_click(
                cx.listener(|this, event: &gpui_kit::ClickEvent, window, cx| {
                    if event.modifiers().shift {
                        this.new_chat(window, cx)
                    } else {
                        this.start_chat(window, cx)
                    }
                }),
            )
    }

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        rows.extend(self.render_import(cx));
        self.push_chats(&mut rows, cx);
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .text_color(cx.theme().sidebar_foreground)
            .track_focus(&self.areas.sidebar)
            .on_key_down(cx.listener(Self::browse_key))
            .child(self.render_sidebar_search(cx))
            .child(
                v_flex()
                    .id("thread-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.areas.list_scroll)
                    .px_2()
                    .pb_2()
                    .children(rows),
            )
            .child(self.render_sidebar_footer(cx))
            .into_any_element()
    }

    /// The chats `keep` lets through, by [`Section`] in its order, each in
    /// the order it is listed in.
    fn sections(&self, keep: impl Fn(&Project, &Thread) -> bool) -> [Vec<Listed<'_>>; 5] {
        let folders = self.settings.project_folders;
        let mut sections: [Vec<Listed>; 5] = Default::default();
        for entry in &self.projects {
            for thread in &entry.threads {
                if keep(&entry.project, thread) {
                    let section = section_of(
                        thread.status,
                        self.thread_flags(thread),
                        self.settings.working_section && !folders,
                    );
                    sections[section as usize].push((thread, &entry.project));
                }
            }
        }
        for listed in &mut sections {
            listed.sort_by_key(|(thread, _)| Reverse(thread.updated_at));
        }
        let [pinned, active, _, _, settled] = &mut sections;
        // A dragged chat sorts where it was dropped.
        let dropped = |(thread, _): &Listed| {
            let key = self.settings.thread_keys.get(thread.id.as_str()).copied();
            Reverse(tempa_engine::order_key(key, thread.updated_at))
        };
        if !folders {
            active.sort_by_key(dropped);
        }
        settled.sort_by_key(dropped);
        // Pins keep the order they were made in.
        pinned.sort_by_key(|(thread, _)| {
            self.settings
                .pinned_threads
                .iter()
                .position(|id| id == thread.id.as_str())
        });
        sections
    }

    /// Every chat of `list`, top to bottom, also those a filter or the
    /// Settled page keeps out of sight.
    pub(super) fn list_order(&self, list: SidebarList) -> Vec<String> {
        let section = match list {
            SidebarList::Pinned => Section::Pinned,
            SidebarList::Active => Section::Active,
            SidebarList::Settled => Section::Settled,
        };
        self.sections(|_, _| true)[section as usize]
            .iter()
            .map(|(thread, _)| thread.id.to_string())
            .collect()
    }

    /// The sidebar's list, top to bottom, so that what the keyboard steps
    /// through is what is drawn.
    fn sidebar_entries(&self) -> Vec<Entry<'_>> {
        let query = self.sidebar_query.as_str();
        let searching = !query.is_empty();
        let folders = self.settings.project_folders;
        let in_scope = |project: &ProjectId| {
            self.project_scope
                .as_ref()
                .is_none_or(|scope| scope == project)
        };
        let sections = self.sections(|project, thread| {
            in_scope(&project.id)
                && (!searching
                    || project.name.to_lowercase().contains(query)
                    || thread.title.to_lowercase().contains(query))
        });
        let nothing_found = searching && sections.iter().all(Vec::is_empty);
        let [pinned, active, working, snoozed, settled] = sections;
        let mut list: Vec<Entry> = pinned
            .into_iter()
            .map(|chat| Entry::Row(chat, PINNED_SECTION, RowKind::Card))
            .collect();
        if list.is_empty() && !searching {
            list.push(Entry::Zone(SidebarList::Pinned, "Drop here to pin"));
        }
        if nothing_found {
            list.push(Entry::Empty("No chats match."));
        }
        if folders {
            self.folder_entries(&mut list, &active);
        } else {
            if self.projects.is_empty() {
                list.push(Entry::Empty("Add a project to start your first chat."));
            }
            if active.is_empty() && !searching {
                list.push(Entry::Zone(SidebarList::Active, "Drop here to keep active"));
            }
            list.extend(rows(active, "thread", RowKind::Card));
        }

        if !working.is_empty() {
            let open = self.working_open || searching;
            list.push(Entry::Header("working", "Working", working.len(), open));
            if open {
                list.extend(rows(working, "thread", RowKind::Card));
            }
        }
        if !snoozed.is_empty() {
            let open = self.snoozed_open || searching;
            list.push(Entry::Header("snoozed", "Snoozed", snoozed.len(), open));
            if open {
                list.extend(rows(snoozed, "snoozed", RowKind::Slim));
            }
        }
        if !settled.is_empty() || (!searching && !self.projects.is_empty()) {
            let open = !settled.is_empty() && (self.settled_open || searching);
            let count = settled.len();
            list.push(Entry::Header("settled", "Settled", count, open));
            if open {
                let page = settled.into_iter().take(self.settled_shown).collect();
                list.extend(rows(page, "settled", RowKind::Slim));
                if count > self.settled_shown {
                    list.push(Entry::ShowMore);
                }
            }
        }
        let archived: Vec<_> = self
            .archived
            .iter()
            .filter(|(project, _)| in_scope(&project.id))
            .collect();
        if !archived.is_empty() && !searching {
            let open = self.archived_open;
            list.push(Entry::Header("archived", "Archived", archived.len(), open));
            if open {
                let archived = archived.into_iter();
                list.extend(archived.map(|(project, thread)| Entry::Archived(project, thread)));
            }
        }
        list
    }

    /// The active chats below their projects' folders.
    fn folder_entries<'a>(&'a self, list: &mut Vec<Entry<'a>>, active: &[Listed<'a>]) {
        let searching = !self.sidebar_query.is_empty();
        let keys: Vec<ProjectKey> = self
            .projects
            .iter()
            .map(|entry| ProjectKey {
                name: entry.project.name.to_lowercase(),
                created_at: entry.project.created_at,
                last_used: entry
                    .threads
                    .iter()
                    .map(|thread| thread.updated_at)
                    .max()
                    .unwrap_or(entry.project.created_at),
                meta: entry.meta.clone(),
            })
            .collect();
        for ix in project_order(&keys, self.settings.project_order) {
            let entry = &self.projects[ix];
            let chats: Vec<Listed> = active
                .iter()
                .copied()
                .filter(|(_, project)| project.id == entry.project.id)
                .collect();
            let hidden = self
                .project_scope
                .as_ref()
                .is_some_and(|scope| *scope != entry.project.id);
            // An archived project keeps a folder only for its active chats.
            if hidden || ((searching || entry.meta.archived) && chats.is_empty()) {
                continue;
            }
            let collapsed = !searching && self.collapsed_projects.contains(&entry.project.id);
            list.push(Entry::Folder(entry, collapsed));
            if entry.threads.is_empty() && !collapsed {
                list.push(Entry::Empty("No chats yet"));
            }
            // A folded folder still shows the chats that wait for the user.
            let folder = chats
                .into_iter()
                .filter(|chat| !collapsed || chat.0.status == ThreadStatus::NeedsApproval);
            list.extend(folder.map(|chat| Entry::Row(chat, "thread", RowKind::Folder)));
        }
    }

    /// The chats listed right now, top to bottom; `mod+1` opens the first.
    pub(super) fn visible_threads(&self) -> Vec<ThreadId> {
        self.sidebar_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Row((thread, _), ..) => Some(thread.id.clone()),
                _ => None,
            })
            .collect()
    }

    fn list_targets(&self) -> Vec<Target> {
        self.sidebar_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Row((thread, _), section, _) => Some(Target::Thread(
                    thread_key(section, &thread.id),
                    thread.id.clone(),
                )),
                Entry::Header(id, ..) => Some(Target::Section(format!("{id}-toggle").into(), id)),
                Entry::Folder(entry, _) => Some(Target::Folder(
                    folder_key(&entry.project.id),
                    entry.project.id.clone(),
                )),
                _ => None,
            })
            .collect()
    }

    /// The row of the chat on screen, else the first one.
    pub(super) fn current_row(&self) -> Option<SharedString> {
        let open = self.open.as_ref().map(|open| &open.thread.id);
        let targets = self.list_targets();
        let threads = || {
            targets.iter().filter_map(|target| match target {
                Target::Thread(key, id) => Some((key, id)),
                _ => None,
            })
        };
        threads()
            .find(|(_, id)| Some(*id) == open)
            .or_else(|| threads().next())
            .map(|(key, _)| key.clone())
    }

    fn section_open(&mut self, id: &str) -> &mut bool {
        match id {
            "working" => &mut self.working_open,
            "snoozed" => &mut self.snoozed_open,
            "settled" => &mut self.settled_open,
            _ => &mut self.archived_open,
        }
    }

    /// Up and Down move between chats without opening them, Right and Left
    /// open and fold groups, F2 renames. Enter and Space click the line, and
    /// Shift+F10 opens its menu.
    fn browse_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let targets = self.list_targets();
        let at = targets
            .iter()
            .position(|target| self.areas.row_is_focused(target.key(), window));
        // The filter and the rename box keep their own keys.
        if at.is_none() && !self.areas.sidebar.is_focused(window) {
            return;
        }
        let focused = at.map(|at| &targets[at]);
        match event.keystroke.key.as_str() {
            key @ ("up" | "down") => {
                let chat = |target: &&Target| matches!(target, Target::Thread(..));
                let next = match at {
                    Some(at) if key == "up" => targets[..at].iter().rev().find(chat),
                    Some(at) => targets[at + 1..].iter().find(chat),
                    None => targets.iter().find(chat),
                };
                if let Some(next) = next {
                    self.areas.focus_row(next.key(), window, cx);
                }
            }
            key @ ("left" | "right") => {
                let open = key == "right";
                match focused {
                    Some(Target::Section(_, id)) => *self.section_open(id) = open,
                    Some(Target::Folder(_, id)) => {
                        if self.collapsed_projects.contains(id) == open {
                            self.toggle_project_collapsed(id, cx);
                        }
                    }
                    _ => return,
                }
            }
            "f2" => match focused {
                Some(Target::Thread(_, id)) => self.start_rename(id.clone(), false, window, cx),
                _ => return,
            },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn push_chats(&self, rows: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let mut number = 0;
        for entry in self.sidebar_entries() {
            let at = rows.len();
            rows.push(match entry {
                Entry::Row(chat, section, kind) => {
                    number += 1;
                    let hint = (self.keys.jump_hints && number <= 9).then_some(number);
                    self.render_thread_row(chat, section, kind, hint, at, cx)
                }
                Entry::Header(id @ "settled", label, count, open) => {
                    let header = self.section_header(id, label, count, open, at, cx);
                    let line = cx.theme().primary;
                    div()
                        .id("settled-drop")
                        .border_1()
                        .border_color(gpui_kit::transparent_black())
                        .rounded(cx.theme().radius)
                        .child(header)
                        .drag_over::<drag::DraggedThread>(move |style, _, _, _| {
                            style.border_color(line)
                        })
                        .on_drop(cx.listener(|this, dragged: &drag::DraggedThread, _, cx| {
                            this.move_thread(&dragged.id, SidebarList::Settled, &[], cx)
                        }))
                        .into_any_element()
                }
                Entry::Header(id, label, count, open) => {
                    self.section_header(id, label, count, open, at, cx)
                }
                Entry::Folder(entry, collapsed) => {
                    self.render_project_header(entry, collapsed, at, cx)
                }
                Entry::Empty(text) => self.empty_line(text, cx),
                Entry::Zone(list, label) => match self.drop_zone(list, label, cx) {
                    Some(zone) => zone,
                    None => continue,
                },
                Entry::ShowMore => Button::new("settled-more")
                    .ghost()
                    .small()
                    .w_full()
                    .label("Show more")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settled_shown += SETTLED_PAGE;
                        cx.notify();
                    }))
                    .into_any_element(),
                Entry::Archived(project, thread) => self.render_archived_row(project, thread, cx),
            });
        }
    }

    /// The key that opens the `number`th chat, shown while the modifier is held.
    fn jump_label(&self, number: usize, cx: &App) -> Option<String> {
        let id = format!("thread.jump.{number}");
        let keys = crate::keybindings::effective(&self.settings.keybindings, cx);
        let chord = (*keys.get(id.as_str())?)?;
        Some(crate::keybindings::display_chord(chord))
    }

    fn empty_line(&self, text: &'static str, cx: &App) -> AnyElement {
        div()
            .px_2p5()
            .py_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .into_any_element()
    }

    /// Search, then the project filter, "add project" and "new chat".
    fn render_sidebar_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let projects: Vec<_> = self
            .projects
            .iter()
            .map(|entry| {
                (
                    entry.project.clone(),
                    entry.repos.clone(),
                    entry.meta.clone(),
                )
            })
            .collect();
        let scope = self.project_scope.clone();
        let scoped = scope.is_some();
        h_flex()
            .flex_none()
            .px_2()
            .py_2()
            .gap_0p5()
            .items_center()
            .child(
                div().flex_1().min_w_0().child(
                    // `Input::h` only sizes multi-line inputs and shadows
                    // `Styled::h`, so set the height through the trait.
                    gpui_kit::Styled::h(
                        Input::new(&self.sidebar_filter)
                            .appearance(false)
                            .px_2()
                            .prefix(
                                Icon::new(IconName::Search)
                                    .small()
                                    .text_color(cx.theme().muted_foreground),
                            ),
                        px(32.),
                    ),
                ),
            )
            .child(
                icon_button("project-scope", IconName::ListFilter)
                    .toggled(scoped)
                    .selected(scoped)
                    .accessibility_label("Filter by project")
                    .tooltip("Filter by project")
                    .dropdown_menu_with_anchor(
                        gpui_kit::Anchor::TopRight,
                        move |menu, window, cx| {
                            let pick = |id: Option<ProjectId>| {
                                let owner = owner.clone();
                                move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.project_scope = id.clone();
                                        cx.notify();
                                    });
                                }
                            };
                            let menu = menu
                                .item(
                                    PopupMenuItem::new("All projects")
                                        .checked(scope.is_none())
                                        .on_click(pick(None)),
                                )
                                .separator();
                            let listed = projects.iter().filter(|(_, _, meta)| !meta.archived);
                            let menu = listed.fold(menu, |menu, (project, ..)| {
                                menu.item(
                                    PopupMenuItem::new(project.name.clone())
                                        .checked(scope.as_ref() == Some(&project.id))
                                        .on_click(pick(Some(project.id.clone()))),
                                )
                            });
                            let (owner, projects) = (owner.clone(), projects.clone());
                            menu.separator().submenu(
                                "Manage projects",
                                window,
                                cx,
                                move |menu, window, cx| {
                                    projects.iter().fold(menu, |menu, (project, repos, meta)| {
                                        let (owner, item) = (owner.clone(), project.clone());
                                        let (repos, meta) = (repos.clone(), meta.clone());
                                        let label = if meta.archived {
                                            format!("{} (archived)", project.name)
                                        } else {
                                            project.name.clone()
                                        };
                                        menu.submenu(label, window, cx, move |menu, _, _| {
                                            Self::project_menu(menu, &owner, &item, &repos, &meta)
                                        })
                                    })
                                },
                            )
                        },
                    ),
            )
            .child(
                icon_button("add-project", IconName::FolderPlus)
                    .accessibility_label("Add project")
                    .tooltip("Add project…")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_add_project(None, window, cx)),
                    ),
            )
            .when(self.sidebar_open, |this| {
                this.child(self.new_chat_button(cx))
            })
            .into_any_element()
    }

    fn render_sidebar_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let has_open = self.open.is_some();
        let memories = self.memories.len();
        let tools_active = matches!(self.page(), Panel::Board | Panel::Memory);
        h_flex()
            .flex_none()
            .p_2()
            .gap_0p5()
            .items_center()
            .child(
                icon_button("open-settings", IconName::Settings)
                    .toggled(self.panel == Panel::Settings)
                    .selected(self.panel == Panel::Settings)
                    .accessibility_label("Settings")
                    .tooltip_with_action("Settings", &OpenSettings, Some(KEY_CONTEXT))
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
            .child(
                icon_button("open-pull-requests", IconName::GitPullRequest)
                    .toggled(self.page() == Panel::Prs)
                    .selected(self.page() == Panel::Prs)
                    .disabled(!has_open)
                    .accessibility_label("Pull requests")
                    .tooltip("Pull requests")
                    .on_click(cx.listener(|this, _, window, cx| this.open_prs(window, cx))),
            )
            .child(
                icon_button("open-usage-overview", IconName::ChartNoAxesColumn)
                    .toggled(self.panel == Panel::Usage)
                    .selected(self.panel == Panel::Usage)
                    .accessibility_label("Usage")
                    .tooltip_with_action("Usage", &OpenUsage, Some(KEY_CONTEXT))
                    .on_click(cx.listener(|this, _, window, cx| this.open_usage(window, cx))),
            )
            .child(
                icon_button("sidebar-tools", IconName::Ellipsis)
                    .toggled(tools_active)
                    .selected(tools_active)
                    .accessibility_label("More tools")
                    .tooltip("Board, memory and devices")
                    .dropdown_menu_with_anchor(gpui_kit::Anchor::BottomLeft, move |menu, _, _| {
                        let (board, memory, devices) =
                            (owner.clone(), owner.clone(), owner.clone());
                        let memory_label = if memories > 0 {
                            format!("Memory ({memories})")
                        } else {
                            "Memory".to_owned()
                        };
                        menu.item(PopupMenuItem::new("Board").on_click(move |_, _, cx| {
                            let _ = board.update(cx, |this, cx| this.toggle_board(cx));
                        }))
                        .item(
                            PopupMenuItem::new(memory_label)
                                .disabled(!has_open)
                                .on_click(move |_, _, cx| {
                                    let _ = memory.update(cx, |this, cx| {
                                        this.panel = Panel::Memory;
                                        this.refresh_side_data(cx);
                                        cx.notify();
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Devices").disabled(!has_open).on_click(
                                move |_, window, cx| {
                                    let _ = devices.update(cx, |this, cx| {
                                        this.open_surface(Surface::Device(0), window, cx)
                                    });
                                },
                            ),
                        )
                    }),
            )
            .into_any_element()
    }

    /// A section's name and size; a click folds it.
    fn section_header(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        open: bool,
        at: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = SharedString::from(format!("{id}-toggle"));
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        ListItem::new(key)
            .track_focus(&focus)
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .mt_1()
            .h(px(32.))
            .px_2p5()
            .rounded(cx.theme().radius)
            .accessibility_label(format!("{label}, {count}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                let open = this.section_open(id);
                *open = !*open;
                cx.notify();
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(div().flex_1().font_medium().child(label))
                    .child(count.to_string())
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall(),
                    ),
            )
            .into_any_element()
    }

    /// What `thread` is up to, when that is more useful than its age.
    fn row_status(&self, thread: &Thread, now: i64, cx: &App) -> Option<RowStatus> {
        let palette = theme::palette(cx);
        let status = |label: SharedString, icon, color| Some(RowStatus { label, icon, color });
        if thread.status == ThreadStatus::Running {
            let word = if self.goals.contains_key(&thread.id) {
                "Goal"
            } else {
                "Working"
            };
            let label = match self.working_since.get(&thread.id) {
                Some(since) => format!("{word} {}", working_label(now - since)),
                None => word.to_owned(),
            };
            return status(label.into(), IconName::CircleDashed, palette.info);
        }
        if self.preparing.contains(&thread.id) {
            return status("Setting up".into(), IconName::CircleDashed, palette.info);
        }
        if thread.status == ThreadStatus::NeedsApproval {
            return status("Approval".into(), IconName::ShieldAlert, palette.warning);
        }
        if self.resumes.contains_key(&thread.id) {
            return status("Limited".into(), IconName::CircleAlert, palette.warning);
        }
        if thread.status == ThreadStatus::Failed {
            return status("Failed".into(), IconName::CircleAlert, cx.theme().danger);
        }
        match self
            .needs_you_reason(thread)
            .filter(|reason| *reason != "Needs approval")
        {
            Some(needs_you::DONE_UNSEEN) => {
                status("Done".into(), IconName::CircleCheck, palette.added)
            }
            Some(reason) => status(reason.into(), IconName::CircleAlert, palette.warning),
            None => None,
        }
    }

    /// One chat in the sidebar. `section` keeps element ids unique between the
    /// lists a chat can appear in.
    fn render_thread_row(
        &self,
        (thread, project): Listed,
        section: &'static str,
        kind: RowKind,
        jump: Option<usize>,
        at: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let now = now_ms();
        let flags = self.thread_flags(thread);
        let row_id = |part: &str| SharedString::from(format!("{part}-{section}-{}", thread.id));
        if self.renaming_thread.as_ref() == Some(&thread.id) && !self.renaming_in_header {
            return h_flex()
                .h(px(36.))
                .px_1()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.rename_input).small().px_2()),
                )
                .child(
                    Button::new(row_id("rename-cancel"))
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label("Cancel rename")
                        .tooltip("Cancel rename")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.renaming_thread = None;
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        let selected = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == thread.id);
        let hover_key = row_id("row");
        let hovered = self.hovered_row.as_ref() == Some(&hover_key)
            || self.areas.keyboard_row.as_ref() == Some(&thread_key(section, &thread.id));
        let jump = jump.and_then(|number| self.jump_label(number, cx));
        let corner = if let Some(jump) = jump {
            div()
                .flex_none()
                .px_1()
                .rounded(px(4.))
                .bg(palette.inset)
                .text_xs()
                .font_medium()
                .text_color(cx.theme().sidebar_foreground)
                .child(jump)
                .into_any_element()
        } else if hovered {
            self.render_row_actions(thread, section, flags, cx)
        } else if let Some(status) = self.row_status(thread, now, cx) {
            h_flex()
                .flex_none()
                .gap_1()
                .items_center()
                .text_xs()
                .font_medium()
                .text_color(status.color)
                .child(Icon::new(status.icon).size(px(14.)))
                .child(status.label)
                .into_any_element()
        } else {
            let until = self.settings.snooze_marks.get(thread.id.as_str());
            let wakes = until
                .filter(|_| flags.snoozed)
                .and_then(|mark| mark.until)
                .map(|until| tempa_engine::wake_label(now, until));
            div()
                .flex_none()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(wakes.unwrap_or_else(|| age(now, thread.updated_at).to_string()))
                .into_any_element()
        };
        let title = |cx: &App| {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .when(kind == RowKind::Card, |this| this.font_medium())
                .text_color(if kind == RowKind::Slim && !selected {
                    palette.text_secondary
                } else {
                    cx.theme().sidebar_foreground
                })
                .child(thread.title.clone())
        };
        let mark = |icon: IconName| {
            Icon::new(icon)
                .size(px(12.))
                .text_color(cx.theme().muted_foreground)
        };
        // The branch has a line of its own; without one the provider's mark
        // moves up beside the title.
        let branch = thread
            .branch
            .clone()
            .filter(|branch| !branch.is_empty())
            .filter(|_| self.settings.sidebar_density == SidebarDensity::Comfortable);
        let has_draft = self
            .drafts
            .get(&thread.id)
            .is_some_and(|draft| !draft.is_empty());
        let body = match kind {
            RowKind::Card => v_flex()
                .w_full()
                .min_w_0()
                .child(
                    h_flex()
                        .h(px(20.))
                        .gap_1p5()
                        .items_center()
                        .child(identity::project_tile(
                            &project.name,
                            self.project_icon(&project.id),
                            16.,
                            cx,
                        ))
                        .when(flags.pinned, |this| this.child(mark(IconName::Pin)))
                        .when(thread.parent_thread_id.is_some(), |this| {
                            this.child(mark(IconName::GitFork))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child(project.name.clone()),
                        )
                        .when(has_draft, |this| this.child(mark(IconName::SquarePen)))
                        .child(corner),
                )
                .child(
                    h_flex()
                        .h(px(24.))
                        .gap_1p5()
                        .items_center()
                        .child(title(cx))
                        .when(branch.is_none(), |this| {
                            this.children(self.thread_provider_mark(thread, cx))
                        }),
                )
                .when_some(branch, |this, branch| {
                    this.child(
                        h_flex()
                            .mt_0p5()
                            .h(px(16.))
                            .gap_1()
                            .items_center()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(mark(if thread.worktree_path.is_some() {
                                IconName::FolderGit2
                            } else {
                                IconName::GitBranch
                            }))
                            .child(div().flex_1().min_w_0().truncate().child(branch))
                            .children(self.thread_provider_mark(thread, cx)),
                    )
                })
                .into_any_element(),
            RowKind::Slim | RowKind::Folder => h_flex()
                .w_full()
                .h(px(20.))
                .gap_2p5()
                .items_center()
                .when(kind == RowKind::Slim, |this| {
                    this.child(
                        identity::project_tile(
                            &project.name,
                            self.project_icon(&project.id),
                            16.,
                            cx,
                        )
                        .opacity(0.7),
                    )
                })
                .child(title(cx))
                .when(has_draft, |this| this.child(mark(IconName::SquarePen)))
                .child(corner)
                .into_any_element(),
        };
        let thread_id = thread.id.clone();
        let (menu_owner, menu_id) = (cx.entity().downgrade(), thread.id.clone());
        let key = thread_key(section, &thread.id);
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        let row =
            div().id(row_id("drag")).child(
                ListItem::new(key)
                    .track_focus(&focus)
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .focus_visible(move |style| style.border_color(ring))
                    .py_2()
                    .px_2p5()
                    .when(kind == RowKind::Folder, |this| this.pl(px(36.)))
                    .rounded(cx.theme().radius)
                    .selected(selected)
                    .accessibility_label(thread.title.clone())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_thread(&thread_id, window, cx)
                    }))
                    // Hover is tracked in state, not toggled with `group_hover` on
                    // `display`: a child that is hidden in prepaint but shown in paint
                    // was never prepainted, and gpui aborts with "must call prepaint
                    // before paint".
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered_row = Some(hover_key.clone());
                        } else if this.hovered_row.as_ref() == Some(&hover_key) {
                            this.hovered_row = None;
                        } else {
                            return;
                        }
                        cx.notify();
                    }))
                    .child(body)
                    .context_menu(move |menu, window, cx| {
                        Self::thread_menu(menu, &menu_owner, &menu_id, flags, false, window, cx)
                    }),
            );
        self.draggable_row(row, thread, cx).into_any_element()
    }

    fn thread_provider_mark(&self, thread: &Thread, cx: &App) -> Option<AnyElement> {
        self.thread_providers
            .get(&thread.id)
            .map(|provider| identity::provider_mark(provider, 14., cx.theme().muted_foreground))
    }

    /// Snooze and settle, in place of a hovered row's status.
    fn render_row_actions(
        &self,
        thread: &Thread,
        section: &str,
        flags: ThreadFlags,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (snooze_id, settle_id) = (thread.id.clone(), thread.id.clone());
        let button = |action: &str, icon| {
            Button::new(SharedString::from(format!(
                "{action}-{section}-{}",
                thread.id
            )))
            .ghost()
            .xsmall()
            .icon(icon)
        };
        let (snooze_icon, snooze_label) = if flags.snoozed {
            (IconName::AlarmClockOff, "Wake")
        } else {
            (IconName::AlarmClock, "Snooze")
        };
        let (settle_icon, settle_label) = if flags.settled {
            (IconName::Undo2, "Bring back")
        } else {
            (IconName::Check, "Settle")
        };
        h_flex()
            .flex_none()
            .gap_px()
            // Clicking an action must never fall through to the row's own click.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(
                !flags.settled && (flags.snoozed || !flags.approval),
                |this| {
                    this.child(
                        button("snooze", snooze_icon)
                            .accessibility_label(snooze_label)
                            .tooltip(snooze_label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if flags.snoozed {
                                    this.wake_thread(&snooze_id, cx)
                                } else {
                                    this.open_snooze_dialog(snooze_id.clone(), window, cx)
                                }
                            })),
                    )
                },
            )
            .when(!flags.busy && !flags.snoozed, |this| {
                this.child(
                    button("settle", settle_icon)
                        .accessibility_label(settle_label)
                        .tooltip(settle_label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settle_thread(&settle_id, !flags.settled, cx)
                        })),
                )
            })
            .into_any_element()
    }

    fn render_archived_row(
        &self,
        project: &Project,
        thread: &Thread,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        let confirm_delete = self.settings.confirm_delete;
        let (restore_id, delete_id) = (thread.id.clone(), thread.id.clone());
        h_flex()
            .h(px(36.))
            .px_2p5()
            .gap_2p5()
            .items_center()
            .child(
                identity::project_tile(&project.name, self.project_icon(&project.id), 16., cx)
                    .opacity(0.7),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(theme::palette(cx).text_secondary)
                    .child(thread.title.clone()),
            )
            .child(
                Button::new(SharedString::from(format!("restore-{}", thread.id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Undo2)
                    .accessibility_label("Restore thread")
                    .tooltip("Restore")
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.restore_thread(&restore_id, cx)),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!("delete-archived-{}", thread.id)))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Trash)
                    .accessibility_label("Delete thread")
                    .tooltip("Delete")
                    .on_click(move |_, window, cx| {
                        Self::ask_remove(
                            &owner,
                            delete_id.clone(),
                            true,
                            confirm_delete,
                            window,
                            cx,
                        )
                    }),
            )
            .into_any_element()
    }

    /// A project's folder: a click folds it, with "new chat" and its menu.
    fn render_project_header(
        &self,
        entry: &ProjectEntry,
        collapsed: bool,
        at: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        let key = folder_key(&entry.project.id);
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        let project = entry.project.clone();
        let (toggle_id, new_id) = (project.id.clone(), project.id.clone());
        let (menu_project, context_project) = (project.clone(), project.clone());
        let (menu_repos, context_repos) = (entry.repos.clone(), entry.repos.clone());
        let (menu_meta, context_meta) = (entry.meta.clone(), entry.meta.clone());
        let (menu_owner, context_owner) = (owner.clone(), owner);
        h_flex()
            .h(px(36.))
            .pr_1()
            .gap_0p5()
            .items_center()
            .child(
                crate::motion::Row::new(
                    h_flex(),
                    key,
                    cx.theme().list_hover.opacity(0.),
                    cx.theme().list_hover,
                )
                .track_focus(&focus)
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .focus_visible(move |style| style.border_color(ring))
                .flex_1()
                .min_w_0()
                .h(px(32.))
                .px_2p5()
                .gap_2()
                .items_center()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_project_collapsed(&toggle_id, cx)
                    }),
                )
                .child(identity::project_tile(
                    &project.name,
                    self.project_icon(&project.id),
                    16.,
                    cx,
                ))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .child(project.name.clone()),
                )
                .child(
                    Icon::new(if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
                )
                .context_menu(move |menu, _, _| {
                    Self::project_menu(
                        menu,
                        &context_owner,
                        &context_project,
                        &context_repos,
                        &context_meta,
                    )
                }),
            )
            .child(
                Button::new(SharedString::from(format!("new-in-{}", project.id)))
                    .ghost()
                    .small()
                    .icon(IconName::SquarePen)
                    .accessibility_label(format!("New chat in {}", project.name))
                    .tooltip("New chat in this project")
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.new_thread(&new_id, window, cx)
                        }),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!("project-menu-{}", project.id)))
                    .ghost()
                    .small()
                    .icon(IconName::Ellipsis)
                    .accessibility_label("Project menu")
                    .tooltip("Project menu")
                    .dropdown_menu(move |menu, _, _| {
                        Self::project_menu(
                            menu,
                            &menu_owner,
                            &menu_project,
                            &menu_repos,
                            &menu_meta,
                        )
                    }),
            )
            .into_any_element()
    }

    /// The new-chat / reveal / remove menu of a project.
    pub(super) fn project_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        project: &Project,
        repos: &[tempa_engine::LinkedRepo],
        meta: &tempa_engine::ProjectMeta,
    ) -> PopupMenu {
        let (wt_owner, wt_id) = (owner.clone(), project.id.clone());
        let (carry_owner, carry_id) = (owner.clone(), project.id.clone());
        let (import_owner, import_id) = (owner.clone(), project.id.clone());
        let (root_owner, root_id) = (owner.clone(), project.id.clone());
        let path = project.root_path.clone();
        let (rm_owner, rm_project) = (owner.clone(), project.clone());
        let (link_owner, link_id) = (owner.clone(), project.id.clone());
        let (defaults_owner, defaults_project) = (owner.clone(), project.clone());
        let (publish_owner, publish_root) = (owner.clone(), project.root_path.clone());
        let menu = menu
            .item(
                context_menu::command("New chat (Worktree)").on_click(move |_, window, cx| {
                    let _ = wt_owner.update(cx, |this, cx| {
                        this.new_chat_isolated(&wt_id, Isolation::Worktree, window, cx)
                    });
                }),
            )
            .item(
                context_menu::command("New chat (Worktree, with my changes)").on_click(
                    move |_, window, cx| {
                        let _ = carry_owner.update(cx, |this, cx| {
                            this.new_chat_with_changes(&carry_id, window, cx)
                        });
                    },
                ),
            )
            .item(
                context_menu::command("Import agent sessions").on_click(move |_, window, cx| {
                    let _ = import_owner
                        .update(cx, |this, cx| this.start_import(&import_id, "", window, cx));
                }),
            )
            .item(context_menu::command("New chat (Project root)").on_click(
                move |_, window, cx| {
                    let _ = root_owner.update(cx, |this, cx| {
                        this.new_chat_isolated(&root_id, Isolation::ProjectRoot, window, cx)
                    });
                },
            ))
            .separator()
            .item(
                context_menu::command("Project defaults…").on_click(move |_, window, cx| {
                    let _ = defaults_owner.update(cx, |this, cx| {
                        this.open_project_defaults(&defaults_project, window, cx)
                    });
                }),
            )
            .item(
                context_menu::command("Publish repository…").on_click(move |_, window, cx| {
                    let _ = publish_owner
                        .update(cx, |this, cx| this.open_publish(&publish_root, window, cx));
                }),
            )
            .item(context_menu::command("Link another repository…").on_click(
                move |_, window, cx| {
                    let _ = link_owner.update(cx, |this, cx| this.link_repo(&link_id, window, cx));
                },
            ));
        let menu = repos.iter().fold(menu, |menu, repo| {
            let (owner, project_id, repo) = (owner.clone(), project.id.clone(), repo.clone());
            menu.item(
                context_menu::command(format!("Unlink {}", repo.name)).on_click(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.unlink_repo(&project_id, &repo, cx));
                }),
            )
        });
        let menu = Self::project_meta_menu(menu.separator(), owner, &project.id, meta);
        menu.separator()
            .item(
                context_menu::command(REVEAL_LABEL)
                    .on_click(move |_, _, _| reveal_in_file_manager(&path)),
            )
            .separator()
            .item(
                context_menu::command("Remove project from Tempa…").on_click(
                    move |_, window, cx| {
                        Self::ask_remove_project(&rm_owner, rm_project.clone(), window, cx);
                    },
                ),
            )
    }

    /// Asks before archiving or deleting `id`, then does it. Without `confirm`
    /// it asks only when a delete would lose commits.
    pub(super) fn ask_remove(
        owner: &WeakEntity<Self>,
        id: ThreadId,
        delete: bool,
        confirm: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let owner = owner.clone();
        // What a delete would leave behind is asked of git first, off the UI
        // thread.
        let asked = id.clone();
        let engine = delete
            .then(|| owner.upgrade().map(|this| this.read(cx).engine.clone()))
            .flatten();
        let worktree = engine.filter(|engine| {
            engine
                .store()
                .get_thread(&id)
                .is_ok_and(|thread| thread.is_some_and(|t| t.worktree_path.is_some()))
        });
        let decide = move |note: Option<CommitsNote>, window: &mut Window, cx: &mut App| {
            if confirm || note.as_ref().is_some_and(|note| note.lost) {
                let note = note.map(|note| note.text);
                Self::confirm_remove(owner, id, delete, note, window, cx);
            } else {
                let _ = owner.update(cx, |this, cx| this.remove_thread(id, delete, window, cx));
            }
        };
        let Some(engine) = worktree else {
            decide(None, window, cx);
            return;
        };
        let note = cx.background_spawn(async move { local_only_note(&engine, &asked) });
        window
            .spawn(cx, async move |cx| {
                let note = note.await;
                let _ = cx.update(|window, cx| decide(note, window, cx));
            })
            .detach();
    }

    fn confirm_remove(
        owner: WeakEntity<Self>,
        id: ThreadId,
        delete: bool,
        note: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        crate::motion::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let id = id.clone();
            let alert = if delete {
                let mut description = "This permanently deletes the thread history. A clean \
                    worktree is removed; a worktree with uncommitted changes stays on disk."
                    .to_owned();
                if let Some(note) = &note {
                    description = format!("{description} {note}");
                }
                alert
                    .title("Delete thread?")
                    .description(description)
                    .ok_text("Delete")
                    .ok_variant(ButtonVariant::Danger)
            } else {
                alert
                    .title("Archive thread?")
                    .description(
                        "The thread leaves the sidebar. Restore it from Archived at any time.",
                    )
                    .ok_text("Archive")
            };
            alert.confirm().on_ok(move |_, window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.remove_thread(id.clone(), delete, window, cx)
                });
                true
            })
        });
    }

    /// Always asks before removing a project from Tempa.
    pub(super) fn ask_remove_project(
        owner: &WeakEntity<Self>,
        project: Project,
        window: &mut Window,
        cx: &mut App,
    ) {
        let owner = owner.clone();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let id = project.id.clone();
            alert
                .title(format!("Remove {} from Tempa?", project.name))
                .description(
                    "The project and its chat history leave Tempa. Files on disk, including \
                     worktrees, are not touched.",
                )
                .ok_text("Remove")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, window, cx| {
                    let _ =
                        owner.update(cx, |this, cx| this.remove_project(id.clone(), window, cx));
                    true
                })
        });
    }

    /// The pin / rename / fork / archive / delete menu of a thread row, used by
    /// the right-click menu and the header's title menu.
    pub(super) fn thread_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        flags: ThreadFlags,
        in_header: bool,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let ThreadFlags {
            pinned,
            snoozed,
            settled,
            keep_active,
            busy,
            approval,
            confirm_archive,
            confirm_delete,
            scratch,
        } = flags;
        let (auto_owner, auto_id) = (owner.clone(), thread_id.clone());
        let (settle_owner, settle_id) = (owner.clone(), thread_id.clone());
        let (pin_owner, pin_id) = (owner.clone(), thread_id.clone());
        let (rename_owner, rename_id) = (owner.clone(), thread_id.clone());
        let copy_id = thread_id.to_string();
        let (fork_owner, fork_id) = (owner.clone(), thread_id.clone());
        let (split_owner, split_id) = (owner.clone(), thread_id.clone());
        let (archive_owner, archive_id) = (owner.clone(), thread_id.clone());
        let (delete_owner, delete_id) = (owner.clone(), thread_id.clone());
        let menu = menu.item(
            context_menu::command(if pinned { "Unpin thread" } else { "Pin thread" }).on_click(
                move |_, _, cx| {
                    let _ = pin_owner.update(cx, |this, cx| this.toggle_pin(&pin_id, cx));
                },
            ),
        );
        let menu = if approval && !snoozed {
            menu.item(context_menu::command("Snooze thread").disabled(true))
        } else {
            Self::snooze_menu(menu, owner, thread_id, snoozed, window, cx)
        };
        let menu = menu.item(
            context_menu::command(if settled {
                "Bring back thread"
            } else {
                "Settle thread"
            })
            .disabled(busy)
            .on_click(move |_, _, cx| {
                let _ = settle_owner
                    .update(cx, |this, cx| this.settle_thread(&settle_id, !settled, cx));
            }),
        );
        let menu = menu
            .submenu("Auto-settle behavior", window, cx, move |menu, _, _| {
                let choice = |label: &'static str, follow: bool| {
                    let (owner, id) = (auto_owner.clone(), auto_id.clone());
                    context_menu::command(label)
                        .checked(follow != keep_active)
                        .on_click(move |_, _, cx| {
                            let _ =
                                owner.update(cx, |this, cx| this.set_auto_settle(&id, follow, cx));
                        })
                };
                menu.item(choice("Follow settings", true))
                    .item(choice("Never", false))
            })
            .item(
                context_menu::command("Rename thread").on_click(move |_, window, cx| {
                    let _ = rename_owner.update(cx, |this, cx| {
                        this.start_rename(rename_id.clone(), in_header, window, cx)
                    });
                }),
            )
            .item(
                context_menu::command("Copy thread ID").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy_id.clone()));
                }),
            )
            .item(
                context_menu::command("Fork thread").on_click(move |_, window, cx| {
                    let _ =
                        fork_owner.update(cx, |this, cx| this.fork_thread_id(&fork_id, window, cx));
                }),
            )
            .item(
                context_menu::command("Open in split view").on_click(move |_, _, cx| {
                    let _ = split_owner.update(cx, |this, cx| this.open_split(&split_id, cx));
                }),
            );
        let menu = Self::move_menu(menu, owner, thread_id, busy);
        let menu = if scratch {
            Self::scratch_menu(menu, owner, thread_id, busy)
        } else {
            menu
        };
        menu.separator()
            .item(
                context_menu::command("Archive thread").on_click(move |_, window, cx| {
                    Self::ask_remove(
                        &archive_owner,
                        archive_id.clone(),
                        false,
                        confirm_archive,
                        window,
                        cx,
                    );
                }),
            )
            .item(
                context_menu::command("Delete thread…").on_click(move |_, window, cx| {
                    Self::ask_remove(
                        &delete_owner,
                        delete_id.clone(),
                        true,
                        confirm_delete,
                        window,
                        cx,
                    );
                }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decision_stays_in_sight_and_quiet_chats_step_aside() {
        use ThreadStatus::{Idle, NeedsApproval, Running};
        let none = ThreadFlags::default();
        let snoozed = ThreadFlags {
            snoozed: true,
            ..none
        };
        let pinned = ThreadFlags {
            pinned: true,
            ..none
        };
        let settled = ThreadFlags {
            settled: true,
            ..none
        };
        assert_eq!(section_of(Idle, none, true), Section::Active);
        assert_eq!(section_of(Running, none, true), Section::Working);
        assert_eq!(section_of(Running, none, false), Section::Active);
        assert_eq!(section_of(Running, pinned, true), Section::Pinned);
        assert_eq!(section_of(Idle, settled, true), Section::Settled);
        assert_eq!(section_of(Idle, snoozed, true), Section::Snoozed);
        assert_eq!(section_of(NeedsApproval, snoozed, true), Section::Active);
    }

    #[gpui_kit::test]
    fn removing_the_filtered_project_shows_the_others_and_back_skips_the_open_chat(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let (kept_dir, gone_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let engine = Engine::open(data.path()).unwrap();
        let kept = engine.add_project(kept_dir.path()).unwrap();
        let gone = engine.add_project(gone_dir.path()).unwrap();
        let chat = |project: &Project, title: &str| {
            engine
                .create_thread(&project.id, title, Isolation::ProjectRoot)
                .unwrap()
        };
        let (first, second, doomed) = (
            chat(&kept, "First"),
            chat(&kept, "Second"),
            chat(&gone, "Doomed"),
        );
        engine
            .settle_threads(&[first.id.as_str()], true)
            .and_then(|_| engine.settings())
            .unwrap();
        cx.update(gpui_kit::init);
        let mut ws = None;
        let frame = cx.open_window(gpui_kit::size(px(1200.), px(800.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            ws = Some(entity.clone());
            gpui_kit::base::Root::new(entity, window, cx)
        });
        let ws = ws.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            ws.update(app, |view, cx| {
                // A pinned or snoozed chat is never also "settled".
                assert!(view.thread_flags(&first).settled);
                view.toggle_pin(&first.id, cx);
                assert!(!view.thread_flags(&first).settled);

                view.open_thread(&second.id, window, cx);
                view.visited_before = vec![first.id.clone(), second.id.clone(), doomed.id.clone()];
                view.project_scope = Some(gone.id.clone());
                view.remove_project(gone.id.clone(), window, cx);
                assert_eq!(view.project_scope, None);
                view.visit_history(true, window, cx);
                assert_eq!(view.open.as_ref().unwrap().thread.id, first.id);
            });
        })
        .unwrap();
    }

    #[test]
    fn working_time_reads_in_one_or_two_units() {
        assert_eq!(working_label(-5), "0s");
        assert_eq!(working_label(41_000), "41s");
        assert_eq!(working_label(134_000), "2m");
        assert_eq!(working_label(3_900_000), "1h 5m");
    }
}

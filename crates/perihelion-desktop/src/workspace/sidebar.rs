//! The sidebar: every chat as a card, newest first, with quiet sections for
//! chats that are working, snoozed, settled or archived.

use perihelion_engine::LocalCommits;
use std::cmp::Reverse;

use gpui_kit::{DragMoveEvent, KeyDownEvent, base::TestSupportExt as _};

use perihelion_engine::{RowLayout, SidebarList};

use super::folders::{Folder, folder_key, more_key};
use super::header::icon_button;
use super::render::context_menu;
use super::settle_sweep::{SweepAction, SweepFrom};
use super::thread_row::{ChatRow, RowKind, RowStatus};
use super::*;

/// Settled chats listed before "Show more".
pub(super) const SETTLED_PAGE: usize = 10;
const SETTLED_MORE: &str = "settled-more";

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
    /// Its title is being written again.
    pub(super) regenerating: bool,
}

impl ThreadFlags {
    fn offers_snooze(self) -> bool {
        !self.settled && !self.snoozed && !self.approval
    }
}

/// How many of a folder's terminals work on something.
fn count_busy(tabs: &[Entity<TerminalView>], cx: &App) -> usize {
    tabs.iter().filter(|tab| tab.read(cx).is_busy()).count()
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

/// Where a row is drawn.
struct Place<'a> {
    /// Keeps element ids unique between the lists a chat can appear in.
    section: &'static str,
    kind: RowKind,
    /// The number of the key that opens it, while the keys are shown.
    jump: Option<usize>,
    /// Its line in the list.
    at: usize,
    layout: &'a RowLayout,
    /// A sweep over the list would act on it.
    swept: bool,
}

/// What becomes of a chat's commits that are not pushed when the chat goes.
pub(super) struct CommitsNote {
    pub(super) text: String,
    /// They are only there, or nobody knows: asked even with the question off.
    pub(super) only_there: bool,
}

/// What to say about commits of the chat `id` that are only on a local branch,
/// or only in its worktree. Blocking: it runs git.
pub(super) fn local_only_note(engine: &Engine, id: &ThreadId) -> Option<CommitsNote> {
    if let Ok(Some(dir)) = engine.users_worktree(id) {
        return Some(CommitsNote {
            text: format!(
                "Perihelion did not make the worktree at {}, so it stays on disk.",
                dir.display()
            ),
            only_there: false,
        });
    }
    let commits = match engine.local_only_commits(id) {
        Ok(commits) => commits?,
        Err(error) => {
            log::warn!("couldn't check the commits of {id}: {error}");
            return Some(CommitsNote {
                text: "Perihelion could not check whether the worktree holds commits that are \
                       nowhere else."
                    .to_owned(),
                only_there: true,
            });
        }
    };
    let only_there = matches!(commits, LocalCommits::Lost { .. });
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
            format!("{count} {commits} on no branch (at {head}), so the worktree stays on disk.")
        }
    };
    Some(CommitsNote { text, only_there })
}

/// What to say once a chat is deleted: about its commits, and about the
/// worktrees that stay.
pub(super) fn after_delete(note: Option<CommitsNote>, kept: &[PathBuf]) -> Option<String> {
    let told = note.as_ref().is_some_and(|note| note.only_there);
    let mut said: Vec<String> = note.map(|note| note.text).into_iter().collect();
    if !kept.is_empty() {
        let kept: Vec<_> = kept.iter().map(|dir| dir.display().to_string()).collect();
        let why = if told {
            "Still on disk"
        } else {
            "Locked, or with work that is nowhere else, so it stays on disk"
        };
        said.push(format!("{why}: {}.", kept.join(", ")));
    }
    (!said.is_empty()).then(|| said.join(" "))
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

pub(super) type Listed<'a> = (&'a Thread, &'a Project);

pub(super) fn rows<'a>(
    chats: Vec<Listed<'a>>,
    section: &'static str,
    kind: RowKind,
) -> impl Iterator<Item = Entry<'a>> {
    chats
        .into_iter()
        .map(move |chat| Entry::Row(chat, section, kind))
}

/// The element id of a chat's row.
pub(super) fn thread_key(section: &str, id: &ThreadId) -> SharedString {
    format!("{section}-{id}").into()
}

/// A line of the list the keyboard can stop at, with its element id.
enum Target {
    Thread(SharedString, ThreadId),
    Section(SharedString, &'static str),
    Folder(SharedString, ProjectId),
    More(SharedString),
}

impl Target {
    fn key(&self) -> &SharedString {
        match self {
            Self::Thread(key, _)
            | Self::Section(key, _)
            | Self::Folder(key, _)
            | Self::More(key) => key,
        }
    }
}

/// One line of the sidebar's list.
pub(super) enum Entry<'a> {
    /// A chat, with the prefix of its element ids.
    Row(Listed<'a>, &'static str, RowKind),
    /// A section's id, name, size and whether it is open.
    Header(&'static str, &'static str, usize, bool),
    Folder(Folder<'a>),
    /// A folder's chats beyond its preview: how many there are to show, or
    /// none left and a way back.
    FolderMore(&'a ProjectId, usize),
    /// Nothing is at work; whether there are settled chats.
    Blank(bool),
    /// Where to drop into an empty list.
    Zone(SidebarList, &'static str),
    /// How many more settled chats a click shows.
    ShowMore(usize),
    Archived(&'a Project, &'a Thread),
    /// Parts the drafts from the chats.
    Line,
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
                && perihelion_engine::is_settled(
                    thread,
                    self.settings.settle_marks.get(thread.id.as_str()).copied(),
                    if self.terminal_at_work(thread) {
                        0
                    } else {
                        self.engine.quiet_days(&self.settings, &thread.id)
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
            regenerating: self.regenerating_titles.contains(&thread.id),
            scratch: self
                .projects
                .iter()
                .any(|entry| entry.scratch && entry.project.id == thread.project_id),
        }
    }

    /// A program runs in a terminal of the chat's own worktree, so the chat
    /// does not settle by itself.
    // shortcut: chats in the project's folder share its terminals, so those do
    // not hold them; per chat once terminals belong to a chat.
    pub(super) fn terminal_at_work(&self, thread: &Thread) -> bool {
        thread.worktree_path.as_deref().is_some_and(|folder| {
            self.busy_terminals
                .borrow()
                .get(std::path::Path::new(folder))
                .is_some_and(|busy| *busy > 0)
        })
    }

    /// A new chat nothing was sent in. It is in no list of chats: what is
    /// written in it stands above them.
    pub(super) fn is_unsent(&self, thread: &Thread) -> bool {
        let listed = |ids: &[String]| ids.iter().any(|id| id == thread.id.as_str());
        self.unsent.contains(&thread.id)
            && thread.status == ThreadStatus::Idle
            // A message on its way is not stored yet.
            && !self.preparing.contains(&thread.id)
            && !listed(&self.settings.pinned_threads)
            && !listed(&self.settings.snoozed_threads)
    }

    /// What the draft of a chat that is not on screen is called.
    pub(super) fn waiting_draft(&self, id: &ThreadId) -> Option<SharedString> {
        let main = self.drafts.get(id).and_then(ComposerDraft::label);
        main.or_else(|| self.draft_beside(id))
    }

    /// What the first of the drafts kept beside a chat's main one is called.
    pub(super) fn draft_beside(&self, id: &ThreadId) -> Option<SharedString> {
        self.spare_drafts.get(id)?.front()?.label()
    }

    /// What the row of an unsent chat says, if it has one. The open chat keeps
    /// the row it had when it was opened, so typing moves nothing.
    fn draft_row(&self, id: &ThreadId) -> Option<SharedString> {
        if self.open.as_ref().is_some_and(|open| open.thread.id == *id) {
            self.opened_draft.clone()
        } else {
            self.waiting_draft(id)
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
        let (rows, blank) = match self.render_sidebar_results(cx) {
            Some(results) => (results, false),
            None => {
                let mut rows: Vec<AnyElement> = Vec::new();
                rows.extend(self.render_import(cx));
                let blank = self.push_chats(&mut rows, cx);
                (rows, blank)
            }
        };
        let chip = self.render_scope_chip(cx).filter(|_| !blank);
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .text_color(cx.theme().sidebar_foreground)
            .track_focus(&self.areas.sidebar)
            .on_key_down(cx.listener(Self::browse_key))
            .child(self.render_sidebar_search(cx))
            .children(chip)
            .child(
                v_flex()
                    .id("thread-list")
                    .on_drag_move(cx.listener(|this, event, _, cx| {
                        let event: &DragMoveEvent<SweepFrom> = event;
                        this.sweep_over(event, None, cx)
                    }))
                    .on_drop(
                        cx.listener(|this, from: &SweepFrom, _, cx| this.apply_sweep(from, cx)),
                    )
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.areas.list_scroll)
                    .px_2()
                    .pb_2()
                    .gap_px()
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
                if keep(&entry.project, thread) && !self.is_unsent(thread) {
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
            Reverse(perihelion_engine::order_key(key, thread.updated_at))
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
    pub(super) fn sidebar_entries(&self) -> Vec<Entry<'_>> {
        let folders = self.settings.project_folders;
        let scope = self.scoped_projects();
        let in_scope = |project: &ProjectId| {
            scope.is_empty() || scope.iter().any(|entry| entry.project.id == *project)
        };
        let sections = self.sections(|project, _| in_scope(&project.id));
        let [pinned, active, working, snoozed, settled] = sections;
        let mut drafts: Vec<Listed> = self
            .projects
            .iter()
            .filter(|entry| in_scope(&entry.project.id))
            .flat_map(|entry| entry.threads.iter().map(|thread| (thread, &entry.project)))
            .filter(|(thread, _)| self.is_unsent(thread) && self.draft_row(&thread.id).is_some())
            .collect();
        drafts.sort_by_key(|(thread, _)| Reverse(thread.created_at));
        let blank = drafts.is_empty()
            && [&pinned, &active, &working, &snoozed].map(Vec::is_empty) == [true; 4]
            && (settled.is_empty() || !scope.is_empty());
        let mut list: Vec<Entry> = rows(drafts, "draft", RowKind::Draft).collect();
        if !list.is_empty() {
            list.push(Entry::Line);
        }
        if pinned.is_empty() {
            list.push(Entry::Zone(SidebarList::Pinned, "Drop here to pin"));
        }
        list.extend(rows(pinned, PINNED_SECTION, RowKind::Card));
        if folders {
            self.folder_entries(&mut list, &active);
        } else {
            if active.is_empty() {
                list.push(Entry::Zone(SidebarList::Active, "Drop here to keep active"));
            }
            list.extend(rows(active, "thread", RowKind::Card));
        }
        if blank && !list.iter().any(|entry| matches!(entry, Entry::Folder(_))) {
            list.push(Entry::Blank(!settled.is_empty()));
        }

        if !working.is_empty() {
            let open = self.working_open;
            list.push(Entry::Header("working", "Working", working.len(), open));
            if open {
                list.extend(rows(working, "thread", RowKind::Card));
            }
        }
        if !snoozed.is_empty() {
            let open = self.snoozed_open;
            list.push(Entry::Header("snoozed", "Snoozed", snoozed.len(), open));
            if open {
                list.extend(rows(snoozed, "snoozed", RowKind::Slim));
            }
        }
        if !settled.is_empty() || !self.projects.is_empty() {
            let open = !settled.is_empty() && self.settled_open;
            let count = settled.len();
            list.push(Entry::Header("settled", "Settled", count, open));
            if open {
                let page = settled.into_iter().take(self.settled_shown).collect();
                list.extend(rows(page, "settled", RowKind::Slim));
                if count > self.settled_shown {
                    let more = (count - self.settled_shown).min(SETTLED_PAGE);
                    list.push(Entry::ShowMore(more));
                }
            }
        }
        let archived: Vec<_> = self
            .archived
            .iter()
            .filter(|(project, _)| in_scope(&project.id))
            .collect();
        if !archived.is_empty() {
            let open = self.archived_open;
            list.push(Entry::Header("archived", "Archived", archived.len(), open));
            if open {
                let archived = archived.into_iter();
                list.extend(archived.map(|(project, thread)| Entry::Archived(project, thread)));
            }
        }
        list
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
        if self.sidebar_search.covers_list() {
            return Vec::new();
        }
        self.sidebar_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Row((thread, _), section, _) => Some(Target::Thread(
                    thread_key(section, &thread.id),
                    thread.id.clone(),
                )),
                Entry::Header(id, _, 1.., _) => {
                    Some(Target::Section(format!("{id}-toggle").into(), id))
                }
                Entry::Folder(folder) => {
                    Some(Target::Folder(folder_key(folder.id()), folder.id().clone()))
                }
                Entry::FolderMore(id, _) => Some(Target::More(more_key(id))),
                Entry::ShowMore(_) => Some(Target::More(SETTLED_MORE.into())),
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
                // A draft is called by what it says.
                Some(Target::Thread(key, id)) if *key != thread_key("draft", id) => {
                    self.start_rename(id.clone(), false, window, cx)
                }
                _ => return,
            },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Whether the list says that there is nothing at work.
    fn push_chats(&self, rows: &mut Vec<AnyElement>, cx: &mut Context<Self>) -> bool {
        let mut blank = false;
        let mut shelf = false;
        let mut number = 0;
        let layout = RowLayout::resolve(&self.settings.sidebar_row_layout);
        let swept = self.swept(cx);
        for entry in self.sidebar_entries() {
            let at = rows.len();
            rows.push(match entry {
                Entry::Row(chat, section, kind) => {
                    number += 1;
                    let place = Place {
                        section,
                        kind,
                        jump: (self.keys.jump_hints && number <= 9).then_some(number),
                        at,
                        layout: &layout,
                        swept: swept
                            .iter()
                            .any(|(of, id)| *of == section && *id == chat.0.id),
                    };
                    self.render_thread_row(chat, place, cx)
                }
                Entry::Header(id, label, count, open) => {
                    // What waits elsewhere sits at the foot of a short list.
                    let first = !std::mem::replace(&mut shelf, true);
                    let accent = cx.theme().primary;
                    div()
                        .id(id)
                        .flex_none()
                        .mx_0p5()
                        .when(first, |this| this.mt_auto())
                        .text_color(cx.theme().muted_foreground)
                        .child(self.section_header(id, label, count, open, at, cx))
                        .when(id == "settled", |this| {
                            this.drag_over::<drag::DraggedThread>(move |style, _, _, _| {
                                style.text_color(accent)
                            })
                            .on_drop(cx.listener(
                                |this, dragged: &drag::DraggedThread, _, cx| {
                                    this.move_thread(&dragged.id, SidebarList::Settled, &[], cx)
                                },
                            ))
                        })
                        .into_any_element()
                }
                Entry::Folder(folder) => self.render_folder(folder, at, cx),
                Entry::FolderMore(id, more) => {
                    let project = id.clone();
                    self.reveal_row(more_key(id), more, at, cx, move |this, _| {
                        if !this.whole_folders.remove(&project) {
                            this.whole_folders.insert(project.clone());
                        }
                    })
                }
                Entry::Blank(settled) => {
                    blank = true;
                    self.render_blank_list(settled, cx)
                }
                Entry::Zone(list, label) => match self.drop_zone(list, label, cx) {
                    Some(zone) => zone,
                    None => continue,
                },
                Entry::ShowMore(more) => {
                    self.reveal_row(SETTLED_MORE.into(), more, at, cx, |this, _| {
                        this.settled_shown += SETTLED_PAGE
                    })
                }
                Entry::Archived(project, thread) => self.render_archived_row(project, thread, cx),
                Entry::Line => div()
                    .mx_2p5()
                    .my_1p5()
                    .h_px()
                    .bg(cx.theme().sidebar_border.opacity(0.6))
                    .into_any_element(),
            });
        }
        blank
    }

    /// The key that opens the `number`th chat, shown while the modifier is held.
    fn jump_label(&self, number: usize, cx: &App) -> Option<String> {
        let id = format!("thread.jump.{number}");
        let keys = crate::keybindings::effective(&self.settings.keybindings, cx);
        let chord = (*keys.get(id.as_str())?)?;
        Some(crate::keybindings::display_chord(chord))
    }

    /// "Show 4 more", or "Show less" when there is nothing `more`.
    fn reveal_row(
        &self,
        key: SharedString,
        more: usize,
        at: usize,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        let (icon, label) = if more > 0 {
            (IconName::ChevronDown, format!("Show {more} more"))
        } else {
            (IconName::ChevronUp, "Show less".to_owned())
        };
        let hover = theme::palette(cx).row_hover;
        h_flex()
            .id(key)
            .test_support()
            .track_focus(&focus)
            .role(gpui_kit::Role::Button)
            .hover(move |style| style.bg(hover))
            .cursor_pointer()
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .flex_none()
            .h(px(36.))
            .px(px(9.))
            .rounded(cx.theme().radius)
            .on_click(cx.listener(move |this, _, _, cx| {
                click(this, cx);
                cx.notify();
            }))
            .child(
                h_flex()
                    .gap_2p5()
                    .items_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(icon).small())
                    .child(label),
            )
            .into_any_element()
    }

    /// Search, then the project filter and "new chat".
    fn render_sidebar_search(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .track_focus(&self.sidebar_search.header)
            // A click beside the box leaves the focus where it is.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .flex_none()
            .px_2()
            .pb_2()
            .gap_1()
            .items_center()
            .child(self.render_search_box(cx))
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .when(!self.projects.is_empty(), |line| {
                        line.child(self.render_project_filter(cx))
                    })
                    .when(self.sidebar_open, |this| {
                        this.child(self.new_chat_button(cx))
                    }),
            )
            .into_any_element()
    }

    fn render_sidebar_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        let has_open = self.open.is_some();
        let memories = self.memories.len();
        let tools_active = matches!(self.page(), Panel::Board | Panel::Memory);
        let linked = |key: &str| !self.settings.hidden_navigation.iter().any(|h| h == key);
        // On a page of every project the links give way to the way back, as in T3 Code.
        let away = matches!(self.page(), Panel::Prs | Panel::Issues);
        let links = (!away).then(|| {
            [
                Some(
                    icon_button("open-settings", IconName::Settings)
                        .size_8()
                        .toggled(self.panel == Panel::Settings)
                        .selected(self.panel == Panel::Settings)
                        .accessibility_label("Settings")
                        .tooltip_with_action("Settings", &OpenSettings, Some(KEY_CONTEXT))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
                        ),
                ),
                linked("pullRequests").then(|| {
                    icon_button("open-pull-requests", IconName::GitPullRequest)
                        .size_8()
                        .accessibility_label("Pull requests")
                        .tooltip("Pull requests")
                        .on_click(cx.listener(|this, _, window, cx| this.open_prs(window, cx)))
                }),
                linked("issues").then(|| {
                    icon_button("open-issues", IconName::CircleDot)
                        .size_8()
                        .accessibility_label("Issues")
                        .tooltip("Issues")
                        .on_click(cx.listener(|this, _, window, cx| this.open_issues(window, cx)))
                }),
                linked("usage").then(|| {
                    icon_button("open-usage-overview", IconName::ChartNoAxesColumn)
                        .size_8()
                        .toggled(self.panel == Panel::Usage)
                        .selected(self.panel == Panel::Usage)
                        .accessibility_label("Usage")
                        .tooltip_with_action("Usage", &OpenUsage, Some(KEY_CONTEXT))
                        .on_click(cx.listener(|this, _, window, cx| this.open_usage(window, cx)))
                }),
            ]
        });
        h_flex()
            .flex_none()
            .p_2()
            .gap_1()
            .items_center()
            .children(away.then(|| {
                Button::new("sidebar-back")
                    .ghost()
                    .small()
                    .flex_1()
                    .icon(IconName::ArrowLeft)
                    .label("Back")
                    .accessibility_label("Back")
                    .on_click(cx.listener(|this, _, window, cx| this.leave_list_page(window, cx)))
            }))
            .children(links.into_iter().flatten().flatten())
            .child(
                icon_button("sidebar-tools", IconName::Ellipsis)
                    .size_8()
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
            .children(self.undo_notice(cx))
            .children(self.update_button(cx))
            .into_any_element()
    }

    /// A section's name and size; a click folds it, unless it is empty.
    fn section_header(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        open: bool,
        at: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = h_flex()
            .w_full()
            .h(px(32.))
            .gap_2()
            .items_center()
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_medium()
                    .child(label),
            )
            .child(count.to_string());
        if count == 0 {
            return line.px_2().into_any_element();
        }
        let key = SharedString::from(format!("{id}-toggle"));
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        line.id(key)
            .test_support()
            .track_focus(&focus)
            .role(gpui_kit::Role::Button)
            .aria_label(format!("{label}, {count}"))
            .aria_expanded(open)
            .px(px(7.))
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                let open = this.section_open(id);
                *open = !*open;
                cx.notify();
            }))
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size_3(),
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

    /// A row whose snooze button left with its menu open, since the chat asks
    /// for approval or moved, is let go: that menu never says it closed.
    pub(super) fn sync_snoozing_row(&mut self) {
        if !self.snoozing_row_drawn.take() {
            self.snoozing_row = None;
        }
    }

    /// Redraws the rows when a program in a terminal started or ended: the
    /// shell does not tell.
    pub(super) fn sync_busy_terminals(&self, cx: &mut Context<Self>) {
        let mut changed = false;
        for (folder, shown) in self.busy_terminals.borrow_mut().iter_mut() {
            let busy = self
                .terminals
                .get(folder)
                .map_or(0, |tabs| count_busy(tabs, cx));
            // Noted for rows out of sight too, or they would redraw for ever.
            changed |= std::mem::replace(shown, busy) != busy;
        }
        if changed {
            cx.notify();
        }
    }

    /// What `thread`'s row shows.
    pub(super) fn chat_row(
        &self,
        (thread, project): Listed,
        flags: ThreadFlags,
        cx: &App,
    ) -> ChatRow {
        let now = now_ms();
        let selected = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == thread.id);
        let unseen = self.unseen.contains(&thread.id);
        let wakes = self
            .settings
            .snooze_marks
            .get(thread.id.as_str())
            .filter(|_| flags.snoozed)
            .and_then(|mark| mark.until)
            .map(|until| perihelion_engine::wake_label(now, until));
        let status = self.row_status(thread, now, cx).or_else(|| {
            // The clock tells a wake time from an age at a glance.
            wakes.map(|label| RowStatus {
                label: label.into(),
                icon: IconName::AlarmClock,
                color: theme::palette(cx).info,
            })
        });
        let folder = thread
            .worktree_path
            .as_deref()
            .map(std::path::Path::new)
            .or_else(|| selected.then_some(std::path::Path::new(&project.root_path)));
        // shortcut: chats in the project's own folder share its terminals, so
        // only the one on screen shows them; count per chat once terminals
        // belong to a chat.
        let terminals = folder.map_or(0, |folder| {
            let tabs = self.terminals.get(folder);
            let busy = tabs.map_or(0, |tabs| count_busy(tabs, cx));
            let mut shown = self.busy_terminals.borrow_mut();
            shown.insert(folder.to_path_buf(), busy);
            busy
        });
        let subagents = self
            .projects
            .iter()
            .filter(|entry| entry.project.id == project.id)
            .flat_map(|entry| &entry.threads)
            .filter(|child| {
                child.parent_thread_id.as_ref() == Some(&thread.id)
                    && child.forked_from_item_id.is_none()
                    && child.status == ThreadStatus::Running
            })
            .count();
        ChatRow {
            title: thread.title.clone().into(),
            project: project.name.clone().into(),
            icon: self.project_icon(&project.id).cloned(),
            branch: thread
                .branch
                .clone()
                .filter(|branch| !branch.is_empty())
                .map(Into::into),
            worktree: thread.worktree_path.is_some(),
            terminals,
            subagents,
            // A named account is `provider@profile`.
            provider: self.thread_providers.get(&thread.id).map(|scope| {
                scope
                    .split('@')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
                    .into()
            }),
            accent: self
                .thread_providers
                .get(&thread.id)
                .and_then(|scope| identity::account_accent(&self.settings, scope)),
            pinned: flags.pinned,
            draft: self
                .drafts
                .get(&thread.id)
                .is_some_and(|draft| !draft.is_empty()),
            status,
            time: age(now, thread.updated_at).to_string().into(),
            selected,
            hovered: false,
            recedes: !selected
                && match thread.status {
                    ThreadStatus::Running => true,
                    ThreadStatus::Failed => false,
                    _ => !unseen && !self.resumes.contains_key(&thread.id),
                },
            open_terminal: None,
        }
    }

    /// One chat in the sidebar.
    fn render_thread_row(
        &self,
        (thread, project): Listed,
        place: Place,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Place {
            section,
            kind,
            jump,
            at,
            layout,
            swept,
        } = place;
        let palette = theme::palette(cx);
        let flags = self.thread_flags(thread);
        let row_id = |part: &str| SharedString::from(format!("{part}-{section}-{}", thread.id));
        if let Some(rename) = self.render_rename(thread, section, cx) {
            return rename;
        }
        let key = thread_key(section, &thread.id);
        let hover_key = row_id("row");
        let snoozing = flags.offers_snooze() && self.snoozing_row.as_ref() == Some(&key);
        let mut row = self.chat_row((thread, project), flags, cx);
        if kind == RowKind::Draft {
            row.title = self.draft_row(&thread.id).unwrap_or_default();
            row.draft = true;
            row.recedes = false;
        }
        row.hovered = self.hovered_row.as_ref() == Some(&hover_key)
            || snoozing
            || self.areas.keyboard_row.as_ref() == Some(&key);
        if row.terminals > 0 {
            let (owner, id) = (cx.entity().downgrade(), thread.id.clone());
            row.open_terminal = Some(Rc::new(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.open_thread(&id, window, cx);
                    if !this.terminal_open {
                        this.toggle_terminal(window, cx);
                    }
                });
            }));
        }
        let jump = jump.and_then(|number| self.jump_label(number, cx));
        let corner = if let Some(jump) = jump {
            Some(
                div()
                    .flex_none()
                    .px_1()
                    .rounded(px(4.))
                    .bg(palette.inset)
                    .text_xs()
                    .font_medium()
                    .text_color(cx.theme().sidebar_foreground)
                    .child(jump)
                    .into_any_element(),
            )
        } else {
            row.hovered
                .then(|| self.render_row_actions(thread, (section, &key), kind, flags, cx))
        };
        let status = match kind {
            RowKind::Draft => Some("Unsent draft".into()),
            _ => row.status.as_ref().map(|status| status.label.clone()),
        };
        let label = [Some(row.title.clone()), status, Some(row.project.clone())];
        let label = label.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let selected = row.selected;
        let draft = (row.draft && !selected).then(|| {
            palette
                .warning
                .opacity(if row.hovered { 0.08 } else { 0.04 })
        });
        let steps_back = row.recedes && !row.hovered && thread.status == ThreadStatus::Running;
        let body = row.render(&key, kind, layout, corner, cx);
        let thread_id = thread.id.clone();
        let (menu_owner, menu_id) = (cx.entity().downgrade(), thread.id.clone());
        let menu_project = project.clone();
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        let swept_id = thread.id.clone();
        // The border that shows the focus is part of the padding.
        let row = div()
            .id(row_id("drag"))
            .on_drag_move(cx.listener(move |this, event, _, cx| {
                let event: &DragMoveEvent<SweepFrom> = event;
                this.sweep_over(event, Some((section, &swept_id)), cx)
            }))
            .when(matches!(kind, RowKind::Card | RowKind::Draft), |this| {
                this.py_0p5()
            })
            .child(
                h_flex()
                    .id(key)
                    .test_support()
                    .track_focus(&focus)
                    .role(gpui_kit::Role::Button)
                    .aria_label(label)
                    .border_1()
                    .border_color(if selected && !cx.theme().is_dark() {
                        cx.theme().sidebar_border.opacity(0.7)
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .focus_visible(move |style| style.border_color(ring))
                    .cursor_pointer()
                    .py(px(7.))
                    .px(px(9.))
                    .when(kind == RowKind::Folder, |this| this.pl(px(35.)))
                    .rounded(cx.theme().radius)
                    .map(|this| match (selected, draft) {
                        (true, _) => this.bg(palette.row_active),
                        (false, Some(color)) => this.bg(color),
                        (false, None) => this.hover(|style| style.bg(palette.row_hover)),
                    })
                    .when(swept, |this| this.bg(cx.theme().primary.opacity(0.12)))
                    .when(steps_back, |this| this.opacity(0.7))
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
                    .context_menu(move |menu, window, cx| match kind {
                        RowKind::Draft => {
                            Self::draft_menu(menu, &menu_owner, &menu_id, &menu_project, flags)
                        }
                        _ => {
                            Self::thread_menu(menu, &menu_owner, &menu_id, flags, false, window, cx)
                        }
                    }),
            );
        self.draggable_row(row, thread, cx).into_any_element()
    }

    /// The box for a new title, in the place of the row that is renamed.
    pub(super) fn render_rename(
        &self,
        thread: &Thread,
        section: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.renaming_thread.as_ref() != Some(&thread.id) || self.renaming_in_header {
            return None;
        }
        let cancel = SharedString::from(format!("rename-cancel-{section}-{}", thread.id));
        Some(
            h_flex()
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
                    Button::new(cancel)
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
                .into_any_element(),
        )
    }

    /// Snooze and settle, in place of a hovered row's status.
    fn render_row_actions(
        &self,
        thread: &Thread,
        (section, key): (&'static str, &SharedString),
        kind: RowKind,
        flags: ThreadFlags,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let from = |action| SweepFrom {
            action,
            section,
            thread: thread.id.clone(),
        };
        let (wake, settle) = (
            from(SweepAction::Wake),
            from(match flags.settled {
                true => SweepAction::Unsettle,
                false => SweepAction::Settle,
            }),
        );
        let (draft_id, wake_id, settle_id) =
            (thread.id.clone(), thread.id.clone(), thread.id.clone());
        let button = |action: &str, icon, label: &'static str| {
            Button::new(SharedString::from(format!("{action}-{key}")))
                .ghost()
                .xsmall()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
        };
        let (settle_icon, settle_label) = if flags.settled {
            (IconName::Undo2, "Bring back")
        } else {
            (IconName::Check, "Settle")
        };
        let has_draft = self
            .drafts
            .get(&thread.id)
            .is_some_and(|draft| !draft.is_empty());
        let (menu_owner, menu_id) = (cx.entity().downgrade(), thread.id.clone());
        let (open_owner, open_key) = (menu_owner.clone(), key.clone());
        let discards = kind == RowKind::Draft || (has_draft && kind == RowKind::Card);
        let actions = h_flex()
            .flex_none()
            .gap_px()
            // Clicking an action must never fall through to the row's own click.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(discards, |this| {
                this.child(
                    button("discard", IconName::X, "Discard draft").on_click(cx.listener(
                        move |this, _, window, cx| this.discard_draft(&draft_id, window, cx),
                    )),
                )
            });
        if kind == RowKind::Draft {
            return actions.into_any_element();
        }
        actions
            .when(flags.snoozed, |this| {
                let button = button("snooze", IconName::AlarmClockOff, "Wake").on_click(
                    cx.listener(move |this, _, _, cx| {
                        // A drag that ends where it began is the sweep's.
                        if !cx.has_active_drag() {
                            this.wake_thread(&wake_id, cx)
                        }
                    }),
                );
                this.child(self.sweep_handle(button, wake, cx))
            })
            .when(flags.offers_snooze(), |this| {
                if self.snoozing_row.as_ref() == Some(key) {
                    self.snoozing_row_drawn.set(true);
                }
                this.child(
                    button("snooze", IconName::Clock, "Snooze")
                        .dropdown_menu(move |menu, _, cx| {
                            Self::snooze_items(menu, &menu_owner, &menu_id, cx)
                        })
                        .anchor(gpui_kit::Anchor::TopRight)
                        // The open menu takes the pointer, so the row is
                        // held as if it were still under it.
                        .on_open_change(move |open, _, cx| {
                            let row = open.then(|| open_key.clone());
                            let _ = open_owner.update(cx, |this, cx| {
                                this.snoozing_row = row;
                                this.snoozing_row_drawn.set(true);
                                cx.notify();
                            });
                        }),
                )
            })
            .when(!flags.busy && !flags.snoozed, |this| {
                let button = button("settle", settle_icon, settle_label)
                    .when(kind == RowKind::Card && !flags.settled, |this| {
                        this.label(settle_label)
                            .text_color(cx.theme().muted_foreground)
                            .mr(px(-2.))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !cx.has_active_drag() {
                            this.settle_thread(&settle_id, !flags.settled, cx)
                        }
                    }));
                this.child(self.sweep_handle(button, settle, cx))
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

    /// The new-chat / reveal / remove menu of a project.
    pub(super) fn project_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        project: &Project,
        repos: &[perihelion_engine::LinkedRepo],
        meta: &perihelion_engine::ProjectMeta,
    ) -> PopupMenu {
        let (wt_owner, wt_id) = (owner.clone(), project.id.clone());
        let (carry_owner, carry_id) = (owner.clone(), project.id.clone());
        let (import_owner, import_id) = (owner.clone(), project.id.clone());
        let (root_owner, root_id) = (owner.clone(), project.id.clone());
        let path = project.root_path.clone();
        let (rm_owner, rm_project) = (owner.clone(), project.clone());
        let (link_owner, link_id) = (owner.clone(), project.id.clone());
        let (import_folders_owner, import_folders_id) = (owner.clone(), project.id.clone());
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
            ))
            .item(
                context_menu::command("Add folders from .code-workspace…").on_click(
                    move |_, window, cx| {
                        let _ = import_folders_owner.update(cx, |this, cx| {
                            this.import_code_workspace(&import_folders_id, window, cx)
                        });
                    },
                ),
            );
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
                context_menu::command("Remove project from Perihelion…").on_click(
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
            if confirm || note.as_ref().is_some_and(|note| note.only_there) {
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
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let id = id.clone();
            let alert = if delete {
                let mut description = "This permanently deletes the thread history. A clean \
                    worktree is removed; one with uncommitted or unfinished work stays on disk."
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

    /// Always asks before removing a project from Perihelion.
    pub(super) fn ask_remove_project(
        owner: &WeakEntity<Self>,
        project: Project,
        window: &mut Window,
        cx: &mut App,
    ) {
        let owner = owner.clone();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let id = project.id.clone();
            alert
                .title(format!("Remove {} from Perihelion?", project.name))
                .description(
                    "The project and its chat history leave Perihelion. Files on disk, including \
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

    /// The menu of a chat that was not sent.
    fn draft_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        thread_id: &ThreadId,
        project: &Project,
        flags: ThreadFlags,
    ) -> PopupMenu {
        let path = project.root_path.clone();
        let (defaults_owner, defaults_project) = (owner.clone(), project.clone());
        let (discard_owner, discard_id) = (owner.clone(), thread_id.clone());
        menu.item(
            context_menu::command("Copy path").on_click(move |_, _, cx| {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path.clone()));
            }),
        )
        .when(!flags.scratch, |menu| {
            menu.item(
                context_menu::command("Project defaults…").on_click(move |_, window, cx| {
                    let _ = defaults_owner.update(cx, |this, cx| {
                        this.open_project_defaults(&defaults_project, window, cx)
                    });
                }),
            )
        })
        .separator()
        .item(
            context_menu::command("Discard draft").on_click(move |_, window, cx| {
                let _ = discard_owner
                    .update(cx, |this, cx| this.discard_draft(&discard_id, window, cx));
            }),
        )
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
            regenerating,
        } = flags;
        let (auto_owner, auto_id) = (owner.clone(), thread_id.clone());
        let (settle_owner, settle_id) = (owner.clone(), thread_id.clone());
        let (pin_owner, pin_id) = (owner.clone(), thread_id.clone());
        let (rename_owner, rename_id) = (owner.clone(), thread_id.clone());
        let (title_owner, title_id) = (owner.clone(), thread_id.clone());
        let copy_id = thread_id.to_string();
        let link = format!("{}{thread_id}", super::references::THREAD_LINK);
        let (link_owner, link_id) = (owner.clone(), thread_id.clone());
        let (fork_owner, fork_id) = (owner.clone(), thread_id.clone());
        let (split_owner, split_id) = (owner.clone(), thread_id.clone());
        let (archive_owner, archive_id) = (owner.clone(), thread_id.clone());
        let (delete_owner, delete_id) = (owner.clone(), thread_id.clone());
        let menu = menu.item(
            context_menu::command(if pinned { "Unpin thread" } else { "Pin thread" }).on_click(
                move |_, window, cx| {
                    let _ = pin_owner
                        .update(cx, |this, cx| this.request_toggle_pin(&pin_id, window, cx));
                },
            ),
        );
        let unread = owner
            .upgrade()
            .and_then(|owner| owner.read(cx).unread(thread_id));
        let (read_owner, read_id) = (owner.clone(), thread_id.clone());
        let menu = menu.when_some(unread, |menu, unread| {
            let label = if unread {
                "Mark as read"
            } else {
                "Mark unread"
            };
            menu.item(context_menu::command(label).on_click(move |_, _, cx| {
                let _ = read_owner.update(cx, |this, cx| this.toggle_read(&read_id, cx));
            }))
        });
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
                context_menu::command(if regenerating {
                    "Regenerating…"
                } else {
                    "Regenerate title"
                })
                .disabled(regenerating)
                .on_click(move |_, _, cx| {
                    let _ = title_owner
                        .update(cx, |this, cx| this.regenerate_title(title_id.clone(), cx));
                }),
            )
            .item(
                context_menu::command("Copy thread ID").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy_id.clone()));
                }),
            )
            .item(
                context_menu::command("Copy link").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(link.clone()));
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
        let menu = Self::popout_menu(menu, owner, thread_id, cx);
        let menu = Self::move_menu(menu, owner, thread_id, busy);
        let menu = if scratch {
            Self::scratch_menu(menu, owner, thread_id, busy)
        } else {
            menu
        };
        let menu = menu.item(
            context_menu::command("Link pull request or issue…").on_click(move |_, window, cx| {
                let _ = link_owner.update(cx, |this, cx| {
                    this.open_link_dialog(link_id.clone(), window, cx)
                });
            }),
        );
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
    fn a_delete_names_every_folder_that_stays() {
        let kept = [PathBuf::from("/w/app"), PathBuf::from("/w/api")];
        let note = |only_there| CommitsNote {
            text: "2 commits.".into(),
            only_there,
        };
        let said = after_delete(Some(note(true)), &kept).unwrap();
        assert_eq!(said, "2 commits. Still on disk: /w/app, /w/api.");
        let said = after_delete(Some(note(false)), &kept[..1]).unwrap();
        assert!(said.starts_with("2 commits. Locked, or") && said.ends_with("/w/app."));
        assert_eq!(after_delete(None, &[]), None);
    }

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
    fn a_new_chat_is_listed_by_its_draft_and_keeps_its_row_while_open(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", UNTITLED]);
        let blank = ids[1].clone();
        let new_chat = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |this, cx| {
                    let project = this.projects[0].project.id.clone();
                    this.new_thread(&project, window, cx);
                })
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|app| owner.read(app).open.as_ref().unwrap().thread.id.clone())
        };
        let write = |text: &'static str, window: &mut Window, app: &mut App| {
            owner.update(app, |this, cx| {
                (this.composer).update(cx, |input, cx| input.set_value(text, window, cx));
            })
        };
        let open = |id: &ThreadId, window: &mut Window, app: &mut App| {
            owner.update(app, |this, cx| this.open_thread(id, window, cx))
        };
        let row = thread_key("draft", &blank);
        cx.update_window(window, |_, window, app| {
            let listed = |app: &App| owner.read(app).visible_threads();
            open(&blank, window, app);
            write("\n Fix the login\nand the logout", window, app);
            assert_eq!(listed(app), [ids[0].clone()], "typing lists nothing");
            open(&ids[0], window, app);
            assert_eq!(listed(app), [blank.clone(), ids[0].clone()]);
            window.render_frame(app);
            assert!(window.try_find(row.clone()).is_some());
            assert_eq!(owner.read(app).draft_row(&blank).unwrap(), "Fix the login");
            // Back in it, the row stays as it was.
            open(&blank, window, app);
            write("", window, app);
            assert_eq!(listed(app).len(), 2);
            write("Something else", window, app);
            assert_eq!(owner.read(app).draft_row(&blank).unwrap(), "Fix the login");
        })
        .unwrap();
        // What was written stays where it is: another new chat opens beside it.
        let second = new_chat(cx);
        assert_ne!(second, blank);
        cx.update_window(window, |_, window, app| {
            let listed = |app: &App| owner.read(app).visible_threads();
            assert_eq!(listed(app), [blank.clone(), ids[0].clone()]);
            assert_eq!(owner.read(app).draft_row(&blank).unwrap(), "Something else");
            window.render_frame(app);
            window.hover(row.clone(), app);
            window.render_frame(app);
            window.click(SharedString::from(format!("discard-{row}")), app);
            assert_eq!(listed(app), [ids[0].clone()]);
            owner.update(app, |this, cx| this.undo_last(window, cx));
            assert_eq!(listed(app), [blank.clone(), ids[0].clone()]);
            // The open one goes from its row too.
            open(&blank, window, app);
            window.render_frame(app);
            window.hover(row.clone(), app);
            window.render_frame(app);
            window.click(SharedString::from(format!("discard-{row}")), app);
            assert_eq!(listed(app), [ids[0].clone()]);
            assert!(owner.read(app).composer.read(app).value().is_empty());
        })
        .unwrap();
        // The empty one is used again.
        assert_eq!(new_chat(cx), blank);
    }

    #[gpui_kit::test]
    fn a_draft_of_an_earlier_run_is_listed_at_once(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;

        let (owner, _, ids, _dirs) = window_with_chats(cx, &["One", UNTITLED]);
        cx.update(|app| {
            owner.update(app, |this, _| {
                this.settings.recover_composer_drafts = true;
                this.engine.save_settings(&this.settings).unwrap();
                assert_eq!(this.visible_threads(), [ids[0].clone()]);
                for id in &ids {
                    let draft = ComposerDraft {
                        text: "Kept".into(),
                        ..Default::default()
                    };
                    assert!(this.persist_composer_draft(id, &draft));
                }
                this.load_saved_drafts();
                assert_eq!(this.visible_threads(), [ids[1].clone(), ids[0].clone()]);
                assert_eq!(this.drafts[&ids[0]].text, "Kept");
            })
        });
    }

    #[gpui_kit::test]
    fn drafts_kept_beside_the_first_are_listed_and_discarded_too(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", UNTITLED]);
        let row = |this: &Workspace| this.draft_row(&ids[1]).map(|name| name.to_string());
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.settings.recover_composer_drafts = true;
                this.engine.save_settings(&this.settings).unwrap();
                for text in ["First", "Second", "Third"] {
                    let draft = ComposerDraft {
                        text: text.into(),
                        ..Default::default()
                    };
                    this.recover_draft(&ids[1], draft, window, cx);
                }
                assert_eq!(row(this).as_deref(), Some("First"));
                this.discard_draft(&ids[1], window, cx);
                assert_eq!(row(this).as_deref(), Some("Second"));

                // As the next run finds them: none of them is the main one.
                this.drafts.clear();
                this.spare_drafts.clear();
                this.load_saved_drafts();
                assert_eq!(row(this).as_deref(), Some("Second"));
                assert_eq!(this.visible_threads(), [ids[1].clone(), ids[0].clone()]);

                // Nor does it lose its row to a stray space, or by being opened.
                let blank = ComposerDraft {
                    text: " ".into(),
                    ..Default::default()
                };
                this.drafts.insert(ids[1].clone(), blank);
                assert_eq!(row(this).as_deref(), Some("Second"));
                this.open_thread(&ids[1], window, cx);
                assert_eq!(row(this).as_deref(), Some("Second"));
                let project = this.open.as_ref().unwrap().project.id.clone();
                this.new_thread(&project, window, cx);
            });
        })
        .unwrap();
        // "New chat" there makes another one.
        cx.executor().allow_parking();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                let open = this.open.as_ref().unwrap().thread.id.clone();
                assert!(!ids.contains(&open));
                this.open_thread(&ids[0], window, cx);
                assert_eq!(row(this).as_deref(), Some("Second"));
            });
            // A draft is called by what it says, so F2 does not rename it.
            window.render_frame(app);
            owner.update(app, |this, cx| {
                this.areas
                    .focus_row(&thread_key("draft", &ids[1]), window, cx)
            });
            window.render_frame(app);
            window.press("f2", app);
            owner.update(app, |this, cx| {
                assert_eq!(this.renaming_thread, None);
                for left in [Some("Third"), None, None] {
                    this.discard_draft(&ids[1], window, cx);
                    assert_eq!(row(this).as_deref(), left);
                }
                this.load_saved_drafts();
                assert_eq!(row(this), None);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_hovered_row_discards_a_draft_with_undo_and_snoozes_from_a_menu(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let row = thread_key("thread", &ids[1]);
        let button = |action: &str| SharedString::from(format!("{action}-{row}"));
        let (discard, snooze) = (button("discard"), button("snooze"));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_thread(&ids[1], window, cx);
                this.composer
                    .update(cx, |input, cx| input.set_value("Not sent", window, cx));
                this.open_thread(&ids[0], window, cx);
            });
            window.render_frame(app);
            assert!(window.try_find(discard.clone()).is_none(), "only on hover");
            window.hover(row.clone(), app);
            window.render_frame(app);
            window.click(discard, app);
            owner.update(app, |this, cx| {
                assert!(!this.drafts.contains_key(&ids[1]));
                this.undo_last(window, cx);
                assert_eq!(this.open.as_ref().unwrap().thread.id, ids[0]);
                assert_eq!(this.drafts[&ids[1]].text, "Not sent");
            });
            window.hover(row.clone(), app);
            window.render_frame(app);
            window.click(snooze, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(owner.read(app).snoozing_row, Some(row));
            crate::settings_view::choose_menu_item(window, "Indefinitely", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let this = owner.read(app);
            let thread = &this.projects[0].threads;
            let thread = thread.iter().find(|thread| thread.id == ids[1]).unwrap();
            assert!(this.is_snoozed(thread));
            assert_eq!(this.snoozing_row, None);
        });
    }

    #[gpui_kit::test]
    fn a_row_is_let_go_when_its_snooze_button_leaves_with_the_menu_open(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let row = thread_key("thread", &ids[1]);
        let asks: fn(&mut Workspace, bool) = |this, asks| {
            let threads = &mut this.projects[0].threads;
            let thread = threads.iter_mut().find(|t| t.title == "Two").unwrap();
            thread.status = if asks {
                ThreadStatus::NeedsApproval
            } else {
                ThreadStatus::Idle
            };
        };
        // Holding Cmd puts the jump keys in the buttons' place.
        let holds_cmd: fn(&mut Workspace, bool) = |this, held| this.keys.jump_hints = held;
        for change in [asks, holds_cmd] {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.hover(row.clone(), app);
                window.render_frame(app);
                window.click(SharedString::from(format!("snooze-{row}")), app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                assert_eq!(owner.read(app).snoozing_row, Some(row.clone()));
                let set = |on: bool, app: &mut App| {
                    owner.update(app, |this, cx| {
                        change(this, on);
                        cx.notify();
                    });
                };
                set(true, app);
                window.render_frame(app);
                window.hover(thread_key("thread", &ids[0]), app);
                window.render_frame(app);
                set(false, app);
                window.render_frame(app);
                assert_eq!(owner.read(app).snoozing_row, None);
                let button = SharedString::from(format!("snooze-{row}"));
                assert!(window.try_find(button).is_none());
            })
            .unwrap();
            cx.run_until_parked();
        }
    }

    #[gpui_kit::test]
    fn rows_redraw_once_when_their_terminal_mark_is_out_of_date(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;

        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| window.render_frame(app))
            .unwrap();
        let redraws = std::rc::Rc::new(Cell::new(0));
        let counted = redraws.clone();
        let _watch =
            cx.update(|app| app.observe(&owner, move |_, _| counted.set(counted.get() + 1)));
        let sync = |stale: bool| {
            cx.update(|app| {
                owner.update(app, |this, cx| {
                    if stale {
                        let mut shown = this.busy_terminals.borrow_mut();
                        *shown.values_mut().next().expect("the open chat's folder") = 1;
                    }
                    this.sync_busy_terminals(cx);
                })
            });
            cx.run_until_parked();
            redraws.replace(0)
        };
        assert_eq!(sync(false), 0);
        assert_eq!(sync(true), 1);
        assert_eq!(sync(false), 0);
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
                view.set_project_scope(vec![gone.id.clone()], cx);
                view.remove_project(gone.id.clone(), window, cx);
                assert!(view.scoped_projects().is_empty());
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

    #[gpui_kit::test]
    fn a_chat_with_no_saved_pick_keeps_its_account(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update(|app| {
            owner.update(app, |this, _| {
                let session = perihelion_core::ProviderSession {
                    id: perihelion_core::ProviderSessionId::generate(),
                    thread_id: ids[0].clone(),
                    provider: "codex".into(),
                    account_id: Some("work".into()),
                    model: "default".into(),
                    native_session_id: None,
                    last_completed_run_ordinal: 0,
                    context_window: None,
                    used_tokens: None,
                    cost_micros: None,
                    native_cost_micros: None,
                    cost_currency: None,
                    created_at: 0,
                };
                this.engine.store().upsert_session(&session).unwrap();
                this.thread_models.remove(&ids[0]);
                for thread in this
                    .projects
                    .iter_mut()
                    .flat_map(|entry| &mut entry.threads)
                {
                    thread.active_session_id = Some(session.id.clone());
                }
                this.reload_row_details();
                assert_eq!(this.thread_providers[&ids[0]], "codex@work");
            })
        });
    }
}

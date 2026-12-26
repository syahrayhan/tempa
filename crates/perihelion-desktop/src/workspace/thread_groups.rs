//! Thread groups (beta) in the sidebar, as in T3 Code: headings over the chats
//! of one goal, the rows of the menus that put chats in and take them out, and
//! what the menu of a heading does. A group never changes a chat's project or
//! folder.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{WindowExt as _, menu::PopupMenu};
use gpui_kit::{Context, Hsla, WeakEntity, Window};
use perihelion_core::{Thread, now_ms};
use perihelion_engine::{ThreadGroup, thread_group_name};

use super::header::icon_button;
use super::sidebar::{Entry as Line, Listed, rows};
use super::thread_row::{RowKind, RowStatus};
use super::*;
use crate::menus::{self, Entry};

/// A list of the sidebar a group has a heading in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupList {
    Pinned,
    Active,
    Snoozed,
    Settled,
}

impl GroupList {
    fn key(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Active => "active",
            Self::Snoozed => "snoozed",
            Self::Settled => "settled",
        }
    }

    /// Whether its headings are open until the user says otherwise.
    fn starts_open(self) -> bool {
        matches!(self, Self::Pinned | Self::Active)
    }
}

/// The heading of a group in one list.
pub(super) struct GroupHead {
    pub(super) list: GroupList,
    pub(super) id: String,
    name: SharedString,
    /// Its chats in this list, those a folded heading keeps out of sight too.
    members: Vec<ThreadId>,
    /// "4", or "4+" when more are behind "Show more".
    count: String,
    pub(super) open: bool,
}

impl GroupHead {
    pub(super) fn key(&self) -> SharedString {
        format!("group-{}-{}", self.list.key(), self.id).into()
    }
}

/// What a row does with the window it belongs to.
fn on(
    owner: &WeakEntity<Workspace>,
    ids: Vec<ThreadId>,
    act: impl Fn(&mut Workspace, &[ThreadId], &mut Window, &mut Context<Workspace>) + 'static,
) -> impl Fn(&mut Window, &mut App) + 'static {
    let owner = owner.clone();
    move |window, cx| {
        let _ = owner.update(cx, |this, cx| act(this, &ids, window, cx));
    }
}

impl Workspace {
    pub(super) fn load_thread_groups(&mut self) {
        match self.engine.thread_groups() {
            Ok(groups) => self.thread_groups = groups,
            Err(error) => log::warn!("couldn't read the thread groups: {error}"),
        }
        self.group_places = self
            .thread_groups
            .iter()
            .enumerate()
            .flat_map(|(at, group)| {
                let members = group.members.iter().enumerate();
                members.map(move |(place, id)| (id.clone(), (at, place)))
            })
            .collect();
    }

    /// The group of `id`, while Thread groups is on.
    pub(super) fn group_of(&self, id: &ThreadId) -> Option<&ThreadGroup> {
        if !self.settings.thread_groups_enabled {
            return None;
        }
        let (at, _) = self.group_places.get(id)?;
        self.thread_groups.get(*at)
    }

    /// Takes the chats of `list` that are in a group out of `chats`, and puts
    /// each group with its chats at the top of `out`. What is left is returned.
    pub(super) fn groups_first<'a>(
        &self,
        out: &mut Vec<Line<'a>>,
        chats: Vec<Listed<'a>>,
        list: GroupList,
        section: &'static str,
        kind: RowKind,
    ) -> Vec<Listed<'a>> {
        let mut grouped: Vec<Vec<_>> = self.thread_groups.iter().map(|_| Vec::new()).collect();
        let mut rest = Vec::new();
        for chat in chats {
            match self.group_places.get(&chat.0.id) {
                Some((at, _)) if self.settings.thread_groups_enabled => grouped[*at].push(chat),
                _ => rest.push(chat),
            }
        }
        for (group, members) in self.thread_groups.iter().zip(grouped) {
            self.push_group(out, group, members, list, section, kind, false);
        }
        rest
    }

    /// Lists `chats` in their order, a group standing where its first chat does.
    /// `hidden` are the chats of the list that are not among them.
    pub(super) fn groups_in_place<'a>(
        &self,
        out: &mut Vec<Line<'a>>,
        chats: Vec<Listed<'a>>,
        hidden: &[Listed<'a>],
        list: GroupList,
        section: &'static str,
        kind: RowKind,
    ) {
        let mut waiting: Vec<Option<Listed<'a>>> = chats.into_iter().map(Some).collect();
        for at in 0..waiting.len() {
            let Some(chat) = waiting[at] else { continue };
            let Some(group) = self.group_of(&chat.0.id) else {
                out.push(Line::Row(chat, section, kind));
                continue;
            };
            let in_it = |thread: &Thread| {
                self.group_of(&thread.id)
                    .is_some_and(|found| found.id == group.id)
            };
            let members: Vec<_> = waiting[at..]
                .iter_mut()
                .filter_map(|slot| slot.take_if(|(thread, _)| in_it(thread)))
                .collect();
            let more = hidden.iter().any(|(thread, _)| in_it(thread));
            self.push_group(out, group, members, list, section, kind, more);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_group<'a>(
        &self,
        out: &mut Vec<Line<'a>>,
        group: &ThreadGroup,
        mut members: Vec<Listed<'a>>,
        list: GroupList,
        section: &'static str,
        kind: RowKind,
        more: bool,
    ) {
        if members.is_empty() {
            return;
        }
        // The first that joined lists first.
        members.sort_by_key(|(thread, _)| self.group_places.get(&thread.id).map(|at| at.1));
        let open = self.group_is_open(list, &group.id);
        let count = format!("{}{}", members.len(), if more { "+" } else { "" });
        out.push(Line::Group(GroupHead {
            list,
            id: group.id.clone(),
            name: group.name.clone().into(),
            members: members
                .iter()
                .map(|(thread, _)| thread.id.clone())
                .collect(),
            count,
            open,
        }));
        let current = self.open.as_ref().map(|open| &open.thread.id);
        members.retain(|(thread, _)| open || Some(&thread.id) == current);
        out.extend(rows(members, section, kind));
    }

    fn group_is_open(&self, list: GroupList, id: &str) -> bool {
        let key = format!("{}:{id}", list.key());
        let chosen = self.settings.thread_group_open.get(&key).copied();
        chosen.unwrap_or_else(|| list.starts_open())
    }

    pub(super) fn set_group_open(
        &mut self,
        list: GroupList,
        id: &str,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let key = format!("{}:{id}", list.key());
        match self.engine.update_settings(|s| {
            s.thread_group_open.insert(key.clone(), open);
        }) {
            Ok(settings) => self.settings = settings,
            Err(error) => self.fail("Couldn't remember the folded group", error),
        }
        cx.notify();
    }

    /// The colour a group and its chats are tinted with, when that is on.
    pub(super) fn group_tint(&self, id: &str, cx: &App) -> Option<Hsla> {
        if !self.settings.thread_group_tint {
            return None;
        }
        let theme = cx.theme();
        let colors = [
            theme.chart_1,
            theme.chart_2,
            theme.chart_3,
            theme.chart_4,
            theme.chart_5,
        ];
        // The same group keeps its colour: its id decides.
        let sum: usize = id.bytes().map(usize::from).sum();
        Some(colors[sum % colors.len()].opacity(0.09))
    }

    /// What a folded heading says in place of its count: the most urgent thing
    /// one of its chats is up to.
    fn group_status(&self, members: &[ThreadId], cx: &App) -> Option<RowStatus> {
        let now = now_ms();
        let urgency = |thread: &Thread| match thread.status {
            ThreadStatus::NeedsApproval => 0,
            ThreadStatus::Running => 1,
            ThreadStatus::Failed => 2,
            _ => 3,
        };
        members
            .iter()
            .filter_map(|id| self.listed(id))
            .filter_map(|thread| Some((urgency(thread), self.row_status(thread, now, cx)?)))
            .min_by_key(|(urgency, _)| *urgency)
            .map(|(_, status)| status)
    }

    pub(super) fn render_group_head(
        &self,
        head: GroupHead,
        at: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = head.key();
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        let muted = theme::palette(cx).sidebar_muted;
        let hover = theme::palette(cx).row_hover;
        let tint = self.group_tint(&head.id, cx);
        let line = cx.theme().primary.opacity(0.12);
        let status = (!head.open)
            .then(|| self.group_status(&head.members, cx))
            .flatten();
        let label = match &status {
            Some(status) => format!("{}, {}", head.name, status.label),
            None => format!("{}, {}", head.name, head.count),
        };
        let GroupHead {
            list,
            id,
            name,
            members,
            count,
            open,
        } = head;
        let owner = cx.entity().downgrade();
        let (menu_owner, menu_id, menu_members) = (owner.clone(), id.clone(), members.clone());
        let (more_id, more_members) = (id.clone(), members.clone());
        let (toggle_id, drop_id) = (id.clone(), id.clone());
        h_flex()
            .id(key.clone())
            .test_support()
            .track_focus(&focus)
            .role(gpui_kit::Role::Button)
            .aria_label(label)
            .aria_expanded(open)
            .flex_none()
            .h(px(32.))
            .px(px(7.))
            .gap_2()
            .items_center()
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .text_sm()
            .when_some(tint, |this, tint| this.bg(tint))
            .hover(move |style| style.bg(hover))
            .drag_over::<drag::DraggedThread>(move |style, _, _, _| style.bg(line))
            .on_drop(
                cx.listener(move |this, dragged: &drag::DraggedThread, _, cx| {
                    this.join_group(&drop_id, std::slice::from_ref(&dragged.id), cx)
                }),
            )
            .on_click(
                cx.listener(move |this, _, _, cx| this.set_group_open(list, &toggle_id, !open, cx)),
            )
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size_3()
                .text_color(muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_medium()
                    .child(name),
            )
            .child(match status {
                Some(status) => h_flex()
                    .flex_none()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(status.color)
                    .child(Icon::new(status.icon).size_3())
                    .child(status.label),
                None => h_flex()
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(count),
            })
            .child(
                // A click on the button must not fold the heading.
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        icon_button(
                            SharedString::from(format!("{key}-more")),
                            IconName::Ellipsis,
                        )
                        .xsmall()
                        .accessibility_label("Group actions")
                        .tooltip("Group actions")
                        .dropdown_menu(move |menu, window, cx| {
                            Self::group_head_menu(
                                menu,
                                &owner,
                                (list, &more_id, &more_members),
                                window,
                                cx,
                            )
                        }),
                    ),
            )
            .context_menu(move |menu, window, cx| {
                Self::group_head_menu(
                    menu,
                    &menu_owner,
                    (list, &menu_id, &menu_members),
                    window,
                    cx,
                )
            })
            .into_any_element()
    }

    fn group_head_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        head: (GroupList, &str, &[ThreadId]),
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(this) = owner.upgrade() else {
            return menu;
        };
        let entries = this.read(cx).group_head_entries(owner, head);
        menus::fill(menu, &entries, window, cx)
    }

    /// The rows of a heading's menu. They act on the chats under it.
    fn group_head_entries(
        &self,
        owner: &WeakEntity<Self>,
        (list, id, members): (GroupList, &str, &[ThreadId]),
    ) -> Vec<Entry> {
        let ids = members.to_vec();
        let group = id.to_owned();
        let projects: Vec<(ProjectId, String)> = self
            .projects
            .iter()
            .filter(|entry| {
                let mut threads = entry.threads.iter();
                threads.any(|thread| members.contains(&thread.id))
            })
            .map(|entry| (entry.project.id.clone(), entry.project.name.clone()))
            .collect();
        let start_in = |label: SharedString, project: ProjectId| {
            let (owner, group) = (owner.clone(), group.clone());
            Entry::new(label).run(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.new_thread_in_group(&group, &project, window, cx)
                });
            })
        };
        let start = match projects.as_slice() {
            [(project, _)] => start_in("New thread in group".into(), project.clone()),
            _ => Entry::new("New thread in group")
                .disabled(projects.is_empty())
                .children(
                    projects
                        .iter()
                        .map(|(project, name)| start_in(name.clone().into(), project.clone()))
                        .collect(),
                ),
        };

        let pin = match list {
            GroupList::Pinned => Some(Entry::new("Unpin group").run(on(
                owner,
                ids.clone(),
                |this, ids, window, cx| this.unpin_picked(ids, window, cx),
            ))),
            GroupList::Active => {
                Some(
                    Entry::new("Pin group").run(on(owner, ids.clone(), |this, ids, _, cx| {
                        for id in ids {
                            if !this.is_pinned(id) {
                                this.toggle_pin(id, cx);
                            }
                        }
                    })),
                )
            }
            _ => None,
        };
        let settle = if list == GroupList::Settled {
            Entry::new("Reopen group").run(on(owner, ids.clone(), |this, ids, _, cx| {
                this.settle_all(ids, false, cx)
            }))
        } else {
            Entry::new("Settle group").run(on(owner, ids.clone(), |this, ids, _, cx| {
                this.settle_picked(ids, cx)
            }))
        };
        let snooze = if list == GroupList::Snoozed {
            Entry::new("Wake group").run(on(owner, ids.clone(), |this, ids, _, cx| {
                for id in ids {
                    this.wake_thread(id, cx);
                }
            }))
        } else {
            let asking = ids.iter().any(|id| {
                self.listed(id)
                    .is_some_and(|thread| thread.status == ThreadStatus::NeedsApproval)
            });
            Entry::new("Snooze group")
                .disabled(asking)
                .children(Self::snooze_entries(owner, &ids, &self.settings, now_ms()))
        };
        let edit = {
            let (owner, group) = (owner.clone(), group.clone());
            Entry::new("Edit group").run(move |window, cx| {
                let _ = owner.update(cx, |this, cx| this.open_rename_group(&group, window, cx));
            })
        };
        let ungroup = {
            let (owner, group) = (owner.clone(), group.clone());
            Entry::new("Ungroup threads").run(move |window, cx| {
                let _ = owner.update(cx, |this, cx| this.ask_ungroup(&group, window, cx));
            })
        };
        menus::groups(vec![
            vec![start],
            [pin, Some(settle), Some(snooze)]
                .into_iter()
                .flatten()
                .collect(),
            vec![edit, ungroup],
        ])
    }

    fn is_pinned(&self, id: &ThreadId) -> bool {
        let mut pins = self.settings.pinned_threads.iter();
        pins.any(|pin| pin == id.as_str())
    }

    /// The groups `ids` could join: those with a chat that is not settled, and
    /// without all of `ids` in them already.
    fn joinable_groups(&self, ids: &[ThreadId]) -> Vec<(String, String)> {
        self.thread_groups
            .iter()
            .filter(|group| !ids.iter().all(|id| group.members.contains(id)))
            .filter(|group| {
                let mut members = group.members.iter().filter_map(|id| self.listed(id));
                members.any(|thread| !self.thread_flags(thread).settled)
            })
            .map(|group| (group.id.clone(), group.name.clone()))
            .collect()
    }

    /// The rows that put `ids` in a group or take them out, none while Thread
    /// groups is off.
    pub(super) fn group_entries(&self, owner: &WeakEntity<Self>, ids: &[ThreadId]) -> Vec<Entry> {
        let subagent = ids
            .iter()
            .any(|id| self.engine.subagent(id).ok().flatten().is_some());
        if !self.settings.thread_groups_enabled || subagent || ids.is_empty() {
            return Vec::new();
        }
        let ids = ids.to_vec();
        let grouped = ids.iter().any(|id| self.group_of(id).is_some());
        let dialog = |label: &'static str| {
            Entry::new(label).run(on(owner, ids.clone(), |this, ids, window, cx| {
                this.open_group_dialog(ids.to_vec(), window, cx)
            }))
        };
        let joinable = self.joinable_groups(&ids);
        let add = if joinable.is_empty() {
            dialog(if grouped {
                "Move to group…"
            } else {
                "Add to group…"
            })
        } else {
            let mut choices: Vec<Entry> = joinable
                .into_iter()
                .map(|(group, name)| {
                    Entry::new(name).run(on(owner, ids.clone(), move |this, ids, _, cx| {
                        this.join_group(&group, ids, cx)
                    }))
                })
                .collect();
            choices.push(dialog("New group…").separated());
            Entry::new(if grouped {
                "Move to group"
            } else {
                "Add to group"
            })
            .children(choices)
        };
        let remove = grouped.then(|| {
            Entry::new("Remove from group").run(on(owner, ids.clone(), |this, ids, _, cx| {
                this.selection.clear();
                let left = this.engine.leave_thread_group(ids);
                this.after_group_change(left, cx);
            }))
        });
        [Some(add), remove].into_iter().flatten().collect()
    }

    fn after_group_change(&mut self, done: perihelion_engine::Result<()>, cx: &mut Context<Self>) {
        if let Err(error) = done {
            self.fail("Couldn't change the thread group", error);
        }
        self.load_thread_groups();
        cx.notify();
    }

    /// Undoes a drag between groups: `id` goes back into `from`, made anew
    /// when the chat was the last one in it.
    pub(super) fn restore_group(
        &mut self,
        id: &ThreadId,
        from: Option<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let ids = std::slice::from_ref(id);
        let done = match from {
            None => self.engine.leave_thread_group(ids),
            Some((group, _)) if self.thread_groups.iter().any(|g| g.id == group) => {
                self.engine.join_thread_group(&group, ids)
            }
            Some((_, name)) => self.engine.create_thread_group(&name, ids).map(drop),
        };
        self.after_group_change(done, cx);
    }

    /// Puts `ids` in the group `group`. A chat that joins a group whose open
    /// chats are all snoozed is snoozed with them.
    pub(super) fn join_group(&mut self, group: &str, ids: &[ThreadId], cx: &mut Context<Self>) {
        self.selection.clear();
        let others: Vec<&Thread> = self
            .thread_groups
            .iter()
            .filter(|listed| listed.id == group)
            .flat_map(|listed| &listed.members)
            .filter(|id| !ids.contains(id))
            .filter_map(|id| self.listed(id))
            .filter(|thread| !self.thread_flags(thread).settled)
            .collect();
        let all_snoozed = !others.is_empty() && others.iter().all(|thread| self.is_snoozed(thread));
        // The latest wake time; none of them means until woken.
        let until: Option<Vec<i64>> = others
            .iter()
            .map(|thread| {
                let mark = self.settings.snooze_marks.get(thread.id.as_str());
                mark.and_then(|mark| mark.until)
            })
            .collect();
        let until = until.and_then(|times| times.into_iter().max());
        let joined = self.engine.join_thread_group(group, ids);
        let sleeps: Vec<ThreadId> = ids
            .iter()
            .filter(|id| {
                self.listed(id).is_some_and(|thread| {
                    thread.status != ThreadStatus::NeedsApproval && !self.is_snoozed(thread)
                })
            })
            .cloned()
            .collect();
        let snooze = joined.is_ok() && all_snoozed && !sleeps.is_empty();
        self.after_group_change(joined, cx);
        if snooze {
            self.snooze_all(&sleeps, until, cx);
        }
    }

    /// A chat dropped on the row of another follows it into its group, or out
    /// of the one it was in.
    pub(super) fn follow_group(
        &mut self,
        moved: &ThreadId,
        target: &ThreadId,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.thread_groups_enabled {
            return;
        }
        let into = self.group_of(target).map(|group| group.id.clone());
        let from = self.group_of(moved).map(|group| group.id.clone());
        if into == from {
            return;
        }
        match into {
            Some(group) => self.join_group(&group, std::slice::from_ref(moved), cx),
            None => {
                let left = self.engine.leave_thread_group(std::slice::from_ref(moved));
                self.after_group_change(left, cx);
            }
        }
    }

    /// Names a group for `ids`, or picks one of those there are.
    fn open_group_dialog(
        &mut self,
        ids: Vec<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Group name"));
        input.update(cx, |state, cx| state.focus(window, cx));
        let entered = ids.clone();
        cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let typed = input.read(cx).value().to_string();
                this.name_group(&entered, &typed, window, cx);
            }
        })
        .detach();
        let owner = cx.entity().downgrade();
        let joinable = self.joinable_groups(&ids);
        crate::dialogs::form(window, cx, move |form, _, cx| {
            let typed = thread_group_name(&input.read(cx).value()).to_lowercase();
            let exists = joinable
                .iter()
                .any(|(_, name)| name.to_lowercase() == typed);
            let matching = joinable
                .iter()
                .filter(|(_, name)| name.to_lowercase().contains(&typed))
                .map(|(group, name)| {
                    let (owner, group, ids) = (owner.clone(), group.clone(), ids.clone());
                    Button::new(SharedString::from(format!("join-group-{group}")))
                        .ghost()
                        .label(name.clone())
                        .accessibility_label(name.clone())
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = owner.update(cx, |this, cx| this.join_group(&group, &ids, cx));
                        })
                });
            let (owner, ids, value) = (owner.clone(), ids.clone(), input.clone());
            form.title("Add to group")
                .width(px(440.))
                .child(Input::new(&input).id("group-name-input"))
                .child(v_flex().items_start().children(matching))
                .footer(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("group-cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("group-save")
                                .primary()
                                .label(if exists {
                                    "Add to group"
                                } else {
                                    "Create group"
                                })
                                .disabled(typed.is_empty())
                                .on_click(move |_, window, cx| {
                                    let typed = value.read(cx).value().to_string();
                                    let _ = owner.update(cx, |this, cx| {
                                        this.name_group(&ids, &typed, window, cx)
                                    });
                                }),
                        ),
                )
        });
    }

    /// The group listed under `typed` takes `ids`, else a new one does.
    pub(super) fn name_group(
        &mut self,
        ids: &[ThreadId],
        typed: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = thread_group_name(typed);
        if name.is_empty() {
            return;
        }
        window.close_dialog(cx);
        let same = self
            .joinable_groups(ids)
            .into_iter()
            .find(|(_, listed)| listed.to_lowercase() == name.to_lowercase());
        match same {
            Some((group, _)) => self.join_group(&group, ids, cx),
            None => {
                self.selection.clear();
                let made = self.engine.create_thread_group(&name, ids);
                self.after_group_change(made, cx);
            }
        }
    }

    fn open_rename_group(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.thread_groups.iter().find(|group| group.id == id) else {
            return;
        };
        let name = group.name.clone();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Group name"));
        input.update(cx, |state, cx| {
            state.set_value(name, window, cx);
            state.focus(window, cx);
        });
        let entered = id.to_owned();
        cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let typed = input.read(cx).value().to_string();
                this.rename_group(&entered, &typed, window, cx);
            }
        })
        .detach();
        let (owner, id) = (cx.entity().downgrade(), id.to_owned());
        crate::dialogs::form(window, cx, move |form, _, _| {
            let (owner, id, value) = (owner.clone(), id.clone(), input.clone());
            form.title("Edit group")
                .description("Change the group's name.")
                .width(px(440.))
                .child(Input::new(&input).id("group-name-input"))
                .footer(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("group-cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("group-save").primary().label("Save").on_click(
                            move |_, window, cx| {
                                let typed = value.read(cx).value().to_string();
                                let _ = owner.update(cx, |this, cx| {
                                    this.rename_group(&id, &typed, window, cx)
                                });
                            },
                        )),
                )
        });
    }

    fn rename_group(&mut self, id: &str, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        if thread_group_name(typed).is_empty() {
            return;
        }
        window.close_dialog(cx);
        let renamed = self.engine.rename_thread_group(id, typed);
        self.after_group_change(renamed, cx);
    }

    fn ask_ungroup(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (owner, id) = (cx.weak_entity(), id.to_owned());
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, id) = (owner.clone(), id.clone());
            alert
                .title("Ungroup threads")
                .description("Threads stay in their current lists.")
                .ok_text("Ungroup threads")
                .confirm()
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        let done = this.engine.dissolve_thread_group(&id);
                        this.after_group_change(done, cx);
                    });
                    true
                })
        });
    }

    /// A chat in `project` that is in the group from the start, so it lists
    /// there once a message is sent in it. An empty one that waits is opened
    /// instead of making another.
    fn new_thread_in_group(
        &mut self,
        group: &str,
        project: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let waiting = self
            .projects
            .iter()
            .filter(|entry| entry.project.id == *project)
            .flat_map(|entry| &entry.threads)
            .find(|thread| {
                self.is_unsent(thread)
                    && self.waiting_draft(&thread.id).is_none()
                    && self
                        .group_of(&thread.id)
                        .is_some_and(|listed| listed.id == group)
            })
            .map(|thread| thread.id.clone());
        if let Some(waiting) = waiting {
            return self.open_thread(&waiting, window, cx);
        }
        let engine = self.engine.clone();
        let (group, project) = (group.to_owned(), project.clone());
        cx.spawn_in(window, async move |this, cx| {
            let made = cx
                .background_spawn(async move {
                    let isolation = engine.default_isolation(&project);
                    let thread = engine.create_unstarted_thread(
                        &project,
                        super::UNTITLED,
                        isolation,
                        false,
                        None,
                    )?;
                    engine.snapshot_new_chat_project_default(&thread)?;
                    engine.join_thread_group(&group, std::slice::from_ref(&thread.id))?;
                    Ok::<_, perihelion_engine::Error>(thread)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match made {
                    Ok(thread) => {
                        this.open_thread(&thread.id, window, cx);
                        this.composer
                            .update(cx, |state, cx| state.focus(window, cx));
                    }
                    Err(error) => this.fail("Couldn't create the chat", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use crate::menus::outline;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};

    /// The sidebar's list as words: `[name count]` for a heading.
    fn lines(cx: &mut TestAppContext, owner: &Entity<Workspace>) -> Vec<String> {
        owner.read_with(cx, |view, _| {
            view.sidebar_entries()
                .into_iter()
                .filter_map(|line| match line {
                    Line::Group(head) => Some(format!("[{} {}]", head.name, head.count)),
                    Line::Row((thread, _), ..) => Some(thread.title.clone()),
                    Line::Header(_, label, ..) => Some(label.to_owned()),
                    _ => None,
                })
                .collect()
        })
    }

    fn change<R>(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        owner: &Entity<Workspace>,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        let done = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |view, cx| act(view, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        done
    }

    fn turn_on(cx: &mut TestAppContext, window: AnyWindowHandle, owner: &Entity<Workspace>) {
        change(cx, window, owner, |view, _, cx| {
            view.settings = view
                .engine
                .update_settings(|s| s.thread_groups_enabled = true)
                .unwrap();
            view.load_thread_groups();
            cx.notify();
        });
    }

    fn menu_of(
        cx: &mut TestAppContext,
        owner: &Entity<Workspace>,
        ids: &[ThreadId],
    ) -> Vec<String> {
        cx.update(|app| {
            owner.update(app, |view, cx| {
                outline(&view.group_entries(&cx.weak_entity(), ids))
            })
        })
    }

    fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click(SharedString::from(id), app);
            window.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_group_heads_its_chats_folds_and_is_hidden_while_off(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        let plain = lines(cx, &owner);
        change(cx, window, &owner, |view, _, _| {
            view.engine.create_thread_group("Ship", &ids[..2]).unwrap();
            view.load_thread_groups();
        });
        // Off by default: the chats list as ever and no menu offers a group.
        assert_eq!(lines(cx, &owner), plain);
        assert!(menu_of(cx, &owner, &ids[2..]).is_empty());

        turn_on(cx, window, &owner);
        assert_eq!(lines(cx, &owner)[..4], ["[Ship 2]", "One", "Two", "Three"]);
        assert_eq!(
            menu_of(cx, &owner, &ids[2..]),
            [
                "Add to group",
                "Add to group > Ship",
                "Add to group > ---",
                "Add to group > New group…",
            ]
        );
        assert_eq!(
            menu_of(cx, &owner, &ids[..1]),
            ["Move to group…", "Remove from group"]
        );
        assert_eq!(menu_of(cx, &owner, &ids[1..])[0], "Move to group");

        let group = owner.read_with(cx, |view, _| view.thread_groups[0].id.clone());
        change(cx, window, &owner, |view, window, cx| {
            view.open_thread(&ids[2], window, cx)
        });
        click(cx, window, format!("group-active-{group}"));
        assert_eq!(lines(cx, &owner)[..2], ["[Ship 2]", "Three"]);
        // The chat on screen stays in sight under its folded heading.
        change(cx, window, &owner, |view, window, cx| {
            view.open_thread(&ids[1], window, cx)
        });
        assert_eq!(lines(cx, &owner)[..3], ["[Ship 2]", "Two", "Three"]);

        // What the heading's own menu offers, and its tint.
        change(cx, window, &owner, |view, _, cx| {
            view.settings.thread_group_tint = true;
            assert!(view.group_tint(&group, cx).is_some());
            let head = (GroupList::Active, group.as_str(), &ids[..2]);
            let rows = outline(&view.group_head_entries(&cx.weak_entity(), head));
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|row| !row.starts_with("Snooze group >"))
                .collect();
            assert_eq!(
                rows,
                [
                    "New thread in group",
                    "---",
                    "Pin group",
                    "Settle group",
                    "Snooze group",
                    "---",
                    "Edit group",
                    "Ungroup threads",
                ]
            );
            cx.notify();
        });

        // Settled, it has a heading there, folded until asked.
        change(cx, window, &owner, |view, window, cx| {
            view.open_thread(&ids[2], window, cx);
            view.settled_open = true;
            view.settle_picked(&ids[..2], cx);
        });
        let settled = lines(cx, &owner);
        assert_eq!(settled[..3], ["Three", "Settled", "[Ship 2]"]);
        assert_eq!(settled.len(), 3);
        click(cx, window, format!("group-settled-{group}"));
        assert_eq!(lines(cx, &owner)[3..5], ["One", "Two"]);
        // With all its chats settled it is no longer offered.
        assert_eq!(menu_of(cx, &owner, &ids[2..]), ["Add to group…"]);
    }

    #[gpui_kit::test]
    fn chats_are_named_into_groups_moved_and_ungrouped(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two", "Three"]);
        turn_on(cx, window, &owner);
        let groups = |cx: &mut TestAppContext| {
            owner.read_with(cx, |view, _| {
                view.thread_groups
                    .iter()
                    .map(|group| (group.name.clone(), group.members.clone()))
                    .collect::<Vec<_>>()
            })
        };
        change(cx, window, &owner, |view, window, cx| {
            view.name_group(&ids[..1], "  Ship ", window, cx);
            // A listed group's name joins it.
            view.name_group(&ids[1..2], "ship", window, cx);
            view.name_group(&ids[2..], "  ", window, cx);
        });
        assert_eq!(groups(cx), [("Ship".into(), ids[..2].to_vec())]);
        // Dropped on a row of a group a chat joins it, and out of one it leaves.
        change(cx, window, &owner, |view, _, cx| {
            view.follow_group(&ids[2], &ids[0], cx)
        });
        assert_eq!(groups(cx), [("Ship".into(), ids.clone())]);
        change(cx, window, &owner, |view, _, cx| {
            view.follow_group(&ids[2], &ids[2], cx);
            view.engine.leave_thread_group(&ids[1..2]).unwrap();
            view.load_thread_groups();
            view.follow_group(&ids[2], &ids[1], cx);
        });
        assert_eq!(groups(cx), [("Ship".into(), ids[..1].to_vec())]);
        // The places the sidebar looks up went with the chats that left.
        owner.read_with(cx, |view, _| {
            assert_eq!(view.group_places, HashMap::from([(ids[0].clone(), (0, 0))]));
        });
        let group = owner.read_with(cx, |view, _| view.thread_groups[0].id.clone());
        change(cx, window, &owner, |view, window, cx| {
            view.rename_group(&group, "Shipped", window, cx)
        });
        assert_eq!(groups(cx)[0].0, "Shipped");
        change(cx, window, &owner, |view, window, cx| {
            view.ask_ungroup(&group, window, cx)
        });
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("ok", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(groups(cx).is_empty());
    }

    #[gpui_kit::test]
    fn a_new_chat_of_a_group_waits_in_it_and_joiners_sleep_with_it(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        turn_on(cx, window, &owner);
        let group = change(cx, window, &owner, |view, window, cx| {
            view.name_group(&ids[..1], "Ship", window, cx);
            view.thread_groups[0].id.clone()
        });
        let project = owner.read_with(cx, |view, _| view.projects[0].project.id.clone());
        let start = |cx: &mut TestAppContext| {
            change(cx, window, &owner, |view, window, cx| {
                view.new_thread_in_group(&group, &project, window, cx)
            });
            owner.read_with(cx, |view, _| view.open.as_ref().unwrap().thread.id.clone())
        };
        let made = start(cx);
        assert_eq!(start(cx), made);
        owner.read_with(cx, |view, _| {
            assert_eq!(
                view.thread_groups[0].members,
                [ids[0].clone(), made.clone()]
            );
            // A plain new chat does not take the group's empty one.
            assert_ne!(view.empty_idle_thread(&project), Some(made.clone()));
        });
        change(cx, window, &owner, |view, window, cx| {
            view.open_thread(&ids[1], window, cx);
            view.engine
                .leave_thread_group(std::slice::from_ref(&made))
                .unwrap();
            view.load_thread_groups();
            view.snooze_thread(&ids[0], Some(now_ms() + 3_600_000), cx);
            view.join_group(&group, &ids[1..], cx);
        });
        owner.read_with(cx, |view, _| {
            let until = |id: &ThreadId| view.settings.snooze_marks[id.as_str()].until;
            assert_eq!(until(&ids[1]), until(&ids[0]));
        });
    }
}

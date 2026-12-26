//! Archived chats by project, to bring back or delete for good.

use super::{
    Group, Look, Sections, SettingsEvent, SettingsView, card, escape_clears, new_input,
    section_with_action,
};
use crate::menus;
use crate::motion::Button;
use crate::review_view::relative_age;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, Subscription, WeakEntity, Window, div,
};
use perihelion_core::{Project, Thread, now_ms};

pub(super) struct ArchivePanel {
    chats: Vec<(Project, Thread)>,
    search: Entity<InputState>,
    _changed: Subscription,
}

impl ArchivePanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let search = new_input(window, cx, "Search archived threads", "");
        let changed = cx.subscribe_in(
            &search,
            window,
            |this: &mut SettingsView, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    escape_clears(&this.archive.search, cx);
                    cx.notify();
                }
            },
        );
        Self {
            chats: Vec::new(),
            search,
            _changed: changed,
        }
    }
}

/// The chats whose title or project name holds `query`, grouped by project,
/// the latest archived first.
fn matching<'a>(
    chats: &'a [(Project, Thread)],
    query: &str,
) -> Vec<(&'a Project, Vec<&'a Thread>)> {
    let query = query.trim().to_lowercase();
    let mut groups: Vec<(&Project, Vec<&Thread>)> = Vec::new();
    for (project, thread) in chats {
        if !thread.title.to_lowercase().contains(&query)
            && !project.name.to_lowercase().contains(&query)
        {
            continue;
        }
        match groups.iter_mut().find(|(p, _)| p.id == project.id) {
            Some((_, threads)) => threads.push(thread),
            None => groups.push((project, vec![thread])),
        }
    }
    for (_, threads) in &mut groups {
        threads.sort_by_key(|thread| std::cmp::Reverse(thread.updated_at));
    }
    groups
}

impl SettingsView {
    pub(crate) fn show_archived(&mut self, chats: Vec<(Project, Thread)>, cx: &mut Context<Self>) {
        self.archive.chats = chats;
        cx.notify();
    }

    pub(super) fn archive_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let mut groups = matching(&self.archive.chats, &self.archive.search.read(cx).value());
        if let Some(picked) = self.scoped() {
            groups.retain(|(project, _)| project.id == *picked);
        }
        let mut body = v_flex().gap_3();
        if !self.archive.chats.is_empty() {
            body = body.child(
                Input::new(&self.archive.search)
                    .cleanable(true)
                    .aria_label("Search archived threads"),
            );
        }
        if groups.is_empty() {
            let note = if self.archive.chats.is_empty() {
                "No archived threads. Threads you archive appear here."
            } else {
                "No matching archived threads."
            };
            body = body.child(card(
                &look,
                vec![
                    div()
                        .px_4()
                        .py_3()
                        .text_sm()
                        .text_color(look.muted)
                        .child(note)
                        .into_any_element(),
                ],
            ));
        }
        let now = now_ms() as u64;
        for (project, threads) in groups {
            let rows = threads
                .into_iter()
                .map(|thread| archived_row(&look, thread, now, cx))
                .collect();
            body = body.child(
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .px_4()
                            .text_xs()
                            .text_color(look.muted)
                            .child(project.name.clone()),
                    )
                    .child(card(&look, rows)),
            );
        }
        let section = section_with_action(
            &look,
            Group::Archived.title(),
            None,
            body.into_any_element(),
        );
        vec![(Group::Archived, section)]
    }
}

fn emits(
    owner: &WeakEntity<SettingsView>,
    event: SettingsEvent,
) -> impl Fn(&mut Window, &mut App) + 'static {
    let owner = owner.clone();
    move |_, cx| {
        let _ = owner.update(cx, |_, cx| cx.emit(event.clone()));
    }
}

fn archived_row(
    look: &Look,
    thread: &Thread,
    now: u64,
    cx: &mut Context<SettingsView>,
) -> AnyElement {
    let title = thread.title.clone();
    let (restore, delete) = (thread.id.clone(), thread.id.clone());
    let owner = cx.entity().downgrade();
    let id = thread.id.clone();
    h_flex()
        .id(SharedString::from(format!("archived-{}", thread.id)))
        .px_4()
        .py_2()
        .gap_2()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_sm().child(title.clone()))
                .child(div().text_xs().text_color(look.muted).child(format!(
                    "Archived {} · Created {}",
                    relative_age(now, thread.updated_at as u64),
                    relative_age(now, thread.created_at as u64),
                ))),
        )
        .child(
            Button::new(SharedString::from(format!("unarchive-{}", thread.id)))
                .label("Unarchive")
                .outline()
                .small()
                .accessibility_label(format!("Unarchive {title}"))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(SettingsEvent::RestoreArchived(restore.clone()));
                })),
        )
        .child(
            Button::new(SharedString::from(format!("delete-{}", thread.id)))
                .icon(IconName::Trash)
                .ghost()
                .small()
                .accessibility_label(format!("Delete {title}"))
                .tooltip("Delete")
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(SettingsEvent::DeleteArchived(delete.clone()));
                })),
        )
        .context_menu(move |menu, window, cx| {
            let entries = menus::archived(
                emits(&owner, SettingsEvent::RestoreArchived(id.clone())),
                emits(&owner, SettingsEvent::DeleteArchived(id.clone())),
            );
            menus::fill(menu, &entries, window, cx)
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_core::{ProjectId, ThreadId, ThreadStatus};

    fn chat(project: &str, title: &str, at: i64) -> (Project, Thread) {
        (
            Project {
                id: ProjectId::from(project.to_string()),
                name: project.into(),
                root_path: String::new(),
                created_at: 0,
            },
            Thread {
                id: ThreadId::from(title.to_string()),
                project_id: ProjectId::from(project.to_string()),
                title: title.into(),
                worktree_path: None,
                branch: None,
                parent_thread_id: None,
                forked_from_item_id: None,
                active_session_id: None,
                status: ThreadStatus::Archived,
                created_at: 0,
                updated_at: at,
            },
        )
    }

    #[test]
    fn an_archived_chats_menu_is_t3_codes() {
        let rows = crate::menus::archived(|_, _| {}, |_, _| {});
        assert_eq!(crate::menus::outline(&rows), ["Unarchive", "Delete"]);
        assert!(rows[1].danger);
    }

    #[test]
    fn archived_chats_group_by_project_newest_first_and_search_both_names() {
        let chats = [
            chat("Site", "Fix login", 1),
            chat("Api", "Add health check", 5),
            chat("Site", "New footer", 9),
        ];
        let titles = |query| -> Vec<Vec<String>> {
            matching(&chats, query)
                .into_iter()
                .map(|(_, threads)| threads.iter().map(|t| t.title.clone()).collect())
                .collect()
        };
        assert_eq!(
            titles(""),
            [vec!["New footer", "Fix login"], vec!["Add health check"]]
        );
        assert_eq!(titles("LOGIN"), [vec!["Fix login"]]);
        assert_eq!(titles("api"), [vec!["Add health check"]]);
    }
}

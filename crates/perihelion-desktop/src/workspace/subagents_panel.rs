//! The Subagents tab: every helper chat and native subagent of the chat, and
//! the way up to the first one.

use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::SubagentStatus;

use super::*;

/// Rows shown before "Show more", and how many each press adds.
const FIRST: usize = 6;
const MORE: usize = 12;

/// What the tab lists, read when something in it changes and not as it draws.
#[derive(Default)]
pub(super) struct SubagentList {
    of: Option<ThreadId>,
    rows: Vec<Listed>,
    /// The chats above this one, the first chat first.
    lineage: Vec<(ThreadId, SharedString)>,
    /// How many rows past [`FIRST`] were asked for.
    more: usize,
}

impl SubagentList {
    /// The chats above `of` and those it started, if the list is `of`'s.
    #[allow(clippy::type_complexity)]
    pub(super) fn family(
        &self,
        of: &ThreadId,
    ) -> (
        Vec<(ThreadId, SharedString)>,
        Vec<(ThreadId, SharedString, &'static str)>,
    ) {
        if self.of.as_ref() != Some(of) {
            return Default::default();
        }
        let below = self.rows.iter();
        let below = below.map(|row| (row.id.clone(), row.title.clone(), row.state));
        (self.lineage.clone(), below.collect())
    }
}

struct Listed {
    id: ThreadId,
    title: SharedString,
    state: &'static str,
    started_at: i64,
    ended_at: Option<i64>,
    model: Option<String>,
    preview: Option<String>,
}

fn native_state(status: SubagentStatus) -> &'static str {
    match status {
        SubagentStatus::Running => "Running",
        SubagentStatus::Waiting => "Waiting",
        SubagentStatus::Completed => "Done",
        SubagentStatus::Failed => "Failed",
        SubagentStatus::Stopped => "Stopped",
        SubagentStatus::Ended => "Ended",
    }
}

fn helper_state(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Running => "Running",
        ThreadStatus::NeedsApproval => "Waiting",
        ThreadStatus::Failed => "Failed",
        ThreadStatus::Idle | ThreadStatus::Archived => "Done",
    }
}

impl Workspace {
    pub(super) fn refresh_subagent_list(&mut self) {
        let Some(open) = &self.open else { return };
        let id = open.thread.id.clone();
        let store = self.engine.store();
        let mut rows = Vec::new();
        for native in self.engine.subagents_of(&id).unwrap_or_default() {
            let Ok(Some(thread)) = store.get_thread(&native.thread_id) else {
                continue;
            };
            rows.push(Listed {
                id: thread.id,
                title: thread.title.into(),
                state: native_state(native.status),
                started_at: native.started_at,
                ended_at: native.ended_at,
                model: native.model,
                preview: native.description,
            });
        }
        let helpers = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .filter(|thread| {
                thread.parent_thread_id.as_ref() == Some(&id)
                    && thread.forked_from_item_id.is_none()
                    && thread.status != ThreadStatus::Archived
            });
        for thread in helpers {
            let run = store.latest_run(&thread.id).ok().flatten();
            let model = run
                .as_ref()
                .and_then(|run| store.get_session(&run.session_id).ok().flatten())
                .map(|session| session.model)
                .filter(|model| !model.is_empty());
            rows.push(Listed {
                id: thread.id.clone(),
                title: thread.title.clone().into(),
                state: helper_state(thread.status),
                started_at: run.as_ref().map_or(thread.created_at, |run| run.started_at),
                ended_at: run.and_then(|run| run.finished_at),
                model,
                preview: None,
            });
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.started_at));
        let mut lineage = Vec::new();
        let mut above = open.thread.parent_thread_id.clone();
        while let Some(parent) = above {
            let Ok(Some(thread)) = store.get_thread(&parent) else {
                break;
            };
            lineage.push((thread.id, thread.title.into()));
            above = thread.parent_thread_id;
            if lineage.len() == 32 {
                break;
            }
        }
        lineage.reverse();
        let more = if self.subagent_list.of.as_ref() == Some(&id) {
            self.subagent_list.more
        } else {
            0
        };
        self.subagent_list = SubagentList {
            of: Some(id),
            rows,
            lineage,
            more,
        };
    }

    pub(super) fn render_subagents_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let list = &self.subagent_list;
        let current = self.open.as_ref().map(|open| &open.thread.id);
        let body = v_flex()
            .id("subagents")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_0p5();
        if list.of.as_ref() != current {
            return body.into_any_element();
        }
        let lineage = list.lineage.iter().enumerate().map(|(ix, (id, title))| {
            let id = id.clone();
            Button::new(SharedString::from(format!("lineage-{ix}")))
                .ghost()
                .xsmall()
                .icon(IconName::ArrowLeft)
                .label(title.clone())
                .tooltip("Open the chat above")
                .on_click(cx.listener(move |this, _, window, cx| this.open_thread(&id, window, cx)))
        });
        let lineage: Vec<_> = lineage.collect();
        let shown = FIRST + list.more;
        let hidden = list.rows.len().saturating_sub(shown);
        let now = perihelion_core::now_ms();
        let rows: Vec<_> = list
            .rows
            .iter()
            .take(shown)
            .map(|row| {
                let time =
                    render::timeline::duration_label(row.ended_at.unwrap_or(now) - row.started_at);
                let caption = [row.model.as_deref(), row.preview.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                let (id, middle) = (row.id.clone(), row.id.clone());
                v_flex()
                    .id(SharedString::from(format!("subagent-listed-{}", row.id)))
                    .test_support()
                    .role(gpui_kit::Role::Button)
                    .aria_label(format!("{}, {}. Open", row.title, row.state))
                    .tab_index(0)
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|row| row.bg(cx.theme().accent))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .text_sm()
                            .child(div().flex_1().min_w_0().truncate().child(row.title.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(palette.text_secondary)
                                    .child(format!("{} · {time}", row.state)),
                            ),
                    )
                    .when(!caption.is_empty(), |this| {
                        this.child(
                            div()
                                .w_full()
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(caption),
                        )
                    })
                    .on_click(
                        cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                            let other = event.modifiers().secondary(cx);
                            this.open_helper(&id, other, window, cx)
                        }),
                    )
                    .on_mouse_down(
                        gpui_kit::MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            this.open_helper(&middle, true, window, cx)
                        }),
                    )
            })
            .collect();
        let count = list.rows.len();
        body.when(!lineage.is_empty(), |body| {
            body.child(h_flex().w_full().flex_wrap().gap_1().children(lineage))
        })
        .children(rows)
        .when(hidden > 0, |body| {
            body.child(
                Button::new("subagents-more")
                    .ghost()
                    .xsmall()
                    .label(format!("Show {} more", hidden.min(MORE)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.subagent_list.more += MORE;
                        cx.notify();
                    })),
            )
        })
        .when(hidden == 0 && list.more > 0, |body| {
            body.child(
                Button::new("subagents-less")
                    .ghost()
                    .xsmall()
                    .label("Show less")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.subagent_list.more = 0;
                        cx.notify();
                    })),
            )
        })
        .child(
            div()
                .px_2()
                .pt_1()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(match count {
                    0 => "No subagents in this thread yet.".to_owned(),
                    1 => "1 subagent".to_owned(),
                    n => format!("{n} subagents"),
                }),
        )
        .into_any_element()
    }
}

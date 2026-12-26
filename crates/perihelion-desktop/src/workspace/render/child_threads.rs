//! The active chat's persisted child threads: delegation and ordinary forks.
//! /btw is an ephemeral side chat and deliberately does not appear here.
use super::*;
use gpui_kit::RenderOnce;

const PAGE_SIZE: usize = 4;
const CARD_BASIS: Pixels = px(224.);

#[derive(Default)]
struct Browse {
    collapsed: bool,
    attention_only: bool,
    page: usize,
}

struct ChildCard {
    id: ThreadId,
    title: SharedString,
    status: ThreadStatus,
}

#[derive(IntoElement)]
struct ChildThreads {
    owner: WeakEntity<Workspace>,
    active: ThreadId,
    parent: Option<(ThreadId, SharedString)>,
    children: Vec<ChildCard>,
    width: Pixels,
}

impl Workspace {
    pub(super) fn render_child_threads(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let threads = &self
            .projects
            .iter()
            .find(|entry| entry.project.id == open.thread.project_id)?
            .threads;
        let belongs_here = |thread: &&Thread| {
            thread.project_id == open.thread.project_id && thread.status != ThreadStatus::Archived
        };
        let mut children = threads
            .iter()
            .filter(belongs_here)
            .filter(|thread| thread.parent_thread_id.as_ref() == Some(&open.thread.id))
            .collect::<Vec<_>>();
        // A background status update should not reorder or steal the keyboard
        // selection. Use creation order rather than last activity or status.
        children.sort_unstable_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.as_str().cmp(a.id.as_str()))
        });
        let parent = open.thread.parent_thread_id.as_ref().and_then(|id| {
            threads
                .iter()
                .filter(belongs_here)
                .find(|thread| &thread.id == id)
                .map(|thread| (thread.id.clone(), thread.title.clone().into()))
        });
        (!children.is_empty() || parent.is_some()).then(|| {
            ChildThreads {
                owner: cx.entity().downgrade(),
                active: open.thread.id.clone(),
                parent,
                children: children
                    .into_iter()
                    .map(|thread| ChildCard {
                        id: thread.id.clone(),
                        title: thread.title.clone().into(),
                        status: thread.status,
                    })
                    .collect(),
                width: self.chat_max_width(),
            }
            .into_any_element()
        })
    }

    /// The same threads as a page of the right panel.
    pub(in crate::workspace) fn render_subagents(&self, cx: &mut Context<Self>) -> AnyElement {
        let threads = self
            .open
            .as_ref()
            .and_then(|open| self.render_child_threads(open, cx));
        div()
            .id("subagents")
            .size_full()
            .overflow_y_scroll()
            .pb_4()
            .children(threads)
            .into_any_element()
    }

    fn open_from_child_threads(
        &mut self,
        displayed: &ThreadId,
        target: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self
            .open
            .as_ref()
            .filter(|open| &open.thread.id == displayed)
        else {
            return;
        };
        let related = self
            .projects
            .iter()
            .find(|entry| entry.project.id == open.thread.project_id)
            .is_some_and(|entry| {
                entry.threads.iter().any(|thread| {
                    &thread.id == target
                        && thread.project_id == open.thread.project_id
                        && thread.status != ThreadStatus::Archived
                        && (thread.parent_thread_id.as_ref() == Some(displayed)
                            || open.thread.parent_thread_id.as_ref() == Some(target))
                })
            });
        if related {
            self.open_thread(target, window, cx);
        }
    }
}

fn attention(status: ThreadStatus) -> bool {
    matches!(status, ThreadStatus::NeedsApproval | ThreadStatus::Failed)
}

fn status_label(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Running => "Running",
        ThreadStatus::NeedsApproval => "Needs approval",
        ThreadStatus::Failed => "Failed",
        ThreadStatus::Idle => "Idle",
        ThreadStatus::Archived => "Archived",
    }
}

fn counts(children: &[ChildCard]) -> (String, usize) {
    let (mut approval, mut failed, mut running, mut idle) = (0, 0, 0, 0);
    for child in children {
        match child.status {
            ThreadStatus::NeedsApproval => approval += 1,
            ThreadStatus::Failed => failed += 1,
            ThreadStatus::Running => running += 1,
            ThreadStatus::Idle => idle += 1,
            ThreadStatus::Archived => {}
        }
    }
    let summary = [
        (
            approval,
            if approval == 1 {
                "needs approval"
            } else {
                "need approval"
            },
        ),
        (failed, "failed"),
        (running, "running"),
        (idle, "idle"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, label)| format!("{count} {label}"))
    .collect::<Vec<_>>()
    .join(" · ");
    (summary, approval + failed)
}

impl ChildThreads {
    fn navigate_button(&self, id: impl Into<gpui_kit::ElementId>, target: &ThreadId) -> Button {
        let owner = self.owner.clone();
        let displayed = self.active.clone();
        let target = target.clone();
        Button::new(id).on_click(move |_, window, cx| {
            let _ = owner.update(cx, |view, cx| {
                view.open_from_child_threads(&displayed, &target, window, cx);
            });
        })
    }

    fn card(&self, child: &ChildCard, cx: &App) -> AnyElement {
        let palette = theme::palette(cx);
        let color = match child.status {
            ThreadStatus::Running => palette.accent,
            ThreadStatus::NeedsApproval => palette.warning,
            ThreadStatus::Failed => cx.theme().danger,
            ThreadStatus::Idle | ThreadStatus::Archived => palette.text_secondary,
        };
        let status = status_label(child.status);
        let label = format!("Open {}, {status}", child.title);
        // The wrapper may shrink below the preferred width; it prevents a
        // long agent title from sizing the grid, even at the narrowest dock.
        div()
            .min_w_0()
            .flex_grow(1.)
            .flex_shrink(1.)
            .flex_basis(CARD_BASIS)
            .child(
                self.navigate_button(
                    SharedString::from(format!("subagent-{}", child.id)),
                    &child.id,
                )
                .outline()
                .small()
                .w_full()
                .min_w_0()
                .h(px(40.))
                .accessibility_label(label.clone())
                .tooltip(label)
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(child.title.clone()),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_xs()
                                .text_color(color)
                                .child(div().size_1p5().flex_none().rounded_full().bg(color))
                                .child(status),
                        ),
                ),
            )
            .into_any_element()
    }
}

impl RenderOnce for ChildThreads {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = theme::palette(cx);
        let state = window.use_keyed_state(
            SharedString::from(format!("child-thread-panel:{}", self.active)),
            cx,
            |_, _| Browse::default(),
        );
        let Browse {
            collapsed,
            attention_only,
            mut page,
        } = *state.read(cx);
        let total = self.children.len();
        let (summary, attention_count) = counts(&self.children);
        let shown = if attention_only {
            attention_count
        } else {
            total
        };
        page = page.min(shown.saturating_sub(1) / PAGE_SIZE);
        let start = page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(shown);
        let collapse_state = state.clone();
        let filter_state = state.clone();
        let previous_state = state.clone();
        let next_state = state.clone();

        v_flex()
            .id("child-thread-panel")
            .test_support()
            .flex_none()
            .w_full()
            .min_w_0()
            .max_w(self.width)
            .mx_auto()
            .px_4()
            .pt_2()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .when_some(self.parent.as_ref(), |header, (id, title)| {
                        header.child(
                            self.navigate_button("child-thread-parent", id)
                                .ghost()
                                .small()
                                .icon(IconName::ArrowLeft)
                                .label("Back to parent")
                                .tooltip(format!("Open parent thread: {title}")),
                        )
                    })
                    .when(total > 0, |header| {
                        header.child(
                            Button::new("child-thread-toggle")
                                .ghost()
                                .small()
                                .icon(if collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .label(format!("Child threads ({total})"))
                                .aria_expanded(!collapsed)
                                .on_click(move |_, _, cx| {
                                    collapse_state.update(cx, |state, cx| {
                                        state.collapsed = !state.collapsed;
                                        cx.notify();
                                    });
                                }),
                        )
                    }),
            )
            .when(total > 0, |panel| {
                panel.child(
                    div()
                        .id("child-thread-summary")
                        .test_support()
                        .aria_label(summary.clone())
                        .min_w_0()
                        .px_2()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(summary),
                )
            })
            .when(!collapsed && total > 0, |panel| {
                let cards = self
                    .children
                    .iter()
                    .filter(|child| !attention_only || attention(child.status))
                    .skip(start)
                    .take(PAGE_SIZE)
                    .map(|child| self.card(child, cx))
                    .collect::<Vec<_>>();
                panel
                    .child(
                        h_flex()
                            .id("child-thread-grid")
                            .test_support()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .gap_1p5()
                            .children(cards),
                    )
                    .when(shown == 0, |panel| {
                        panel.child(
                            div()
                                .px_2()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child("No child threads need attention."),
                        )
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .when(attention_count > 0 || attention_only, |actions| {
                                actions.child(
                                    Button::new("child-thread-attention")
                                        .outline()
                                        .small()
                                        .label(format!("Needs attention ({attention_count})"))
                                        .toggled(attention_only)
                                        .on_click(move |_, _, cx| {
                                            filter_state.update(cx, |state, cx| {
                                                state.attention_only = !state.attention_only;
                                                state.page = 0;
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                            .when(shown > PAGE_SIZE, |actions| {
                                actions
                                    .child(
                                        Button::new("child-thread-prev")
                                            .ghost()
                                            .small()
                                            .icon(IconName::ChevronLeft)
                                            .accessibility_label("Previous child threads")
                                            .disabled(page == 0)
                                            .on_click(move |_, _, cx| {
                                                previous_state.update(cx, |state, cx| {
                                                    state.page = page.saturating_sub(1);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.text_secondary)
                                            .child(format!("{}–{end} of {shown}", start + 1)),
                                    )
                                    .child(
                                        Button::new("child-thread-next")
                                            .ghost()
                                            .small()
                                            .icon(IconName::ChevronRight)
                                            .accessibility_label("Next child threads")
                                            .disabled(end == shown)
                                            .on_click(move |_, _, cx| {
                                                next_state.update(cx, |state, cx| {
                                                    state.page = page + 1;
                                                    cx.notify();
                                                });
                                            }),
                                    )
                            }),
                    )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    fn card_id(id: &ThreadId) -> SharedString {
        format!("subagent-{id}").into()
    }

    #[gpui_kit::test]
    fn child_threads_reflow_page_and_open_in_the_right_chat_without_agents(
        cx: &mut TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let other_repo = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let other_project = engine.add_project(other_repo.path()).unwrap();
        let parent = engine
            .create_thread(&project.id, "Parent", Isolation::ProjectRoot)
            .unwrap();
        let sibling = engine
            .create_thread(&project.id, "Another parent", Isolation::ProjectRoot)
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings.default_provider_id = Some("perihelion-demo".into());
        settings.message_width = perihelion_engine::ChatWidth::Wide;
        engine.save_settings(&settings).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }

        let create_child =
            |project_id: &ProjectId, parent_thread_id: &ThreadId, title, created_at, status| {
                let child = Thread {
                    id: ThreadId::generate(),
                    project_id: project_id.clone(),
                    title,
                    worktree_path: None,
                    branch: None,
                    parent_thread_id: Some(parent_thread_id.clone()),
                    forked_from_item_id: None,
                    active_session_id: None,
                    status,
                    created_at,
                    updated_at: created_at,
                };
                engine.store().insert_thread(&child).unwrap();
                child
            };
        let children = (0..10)
            .map(|ix| {
                let title = if ix == 9 {
                    format!("Long title {}", "unbroken".repeat(60))
                } else {
                    format!("Child {ix}")
                };
                let status = match ix {
                    2 | 8 => ThreadStatus::NeedsApproval,
                    3 | 7 => ThreadStatus::Failed,
                    0 | 9 => ThreadStatus::Running,
                    _ => ThreadStatus::Idle,
                };
                create_child(&project.id, &parent.id, title, ix, status)
            })
            .collect::<Vec<_>>();
        let unrelated = create_child(
            &other_project.id,
            &parent.id,
            "Other project's child".into(),
            20,
            ThreadStatus::Idle,
        );
        let sibling_child = create_child(
            &project.id,
            &sibling.id,
            "Sibling's child".into(),
            21,
            ThreadStatus::Idle,
        );

        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(size(px(1420.), px(840.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = workspace.unwrap();
        let view = frame.into();
        let card = |ix: usize| card_id(&children[ix].id);

        cx.update_window(view, |_, window, app| {
            app.set_reduce_motion(true);
            workspace.update(app, |ws, cx| ws.open_thread(&parent.id, window, cx));
            window.render_frame(app);
            assert_eq!(
                window.find("child-thread-toggle").label(),
                Some("Child threads (10)")
            );
            assert_eq!(
                window.find("child-thread-summary").label(),
                Some("2 need approval · 2 failed · 2 running · 4 idle"),
            );
            let a = window.find(card(9)).bounds();
            let b = window.find(card(8)).bounds();
            assert_eq!(a.top(), b.top(), "the wide layout fits neighboring cards");
            assert_eq!(
                window.find(card(9)).label(),
                Some(format!("Open {}, Running", children[9].title).as_str()),
                "the truncated title remains accessible in full",
            );
            assert!(window.try_find(card_id(&unrelated.id)).is_none());
            assert!(window.try_find(card_id(&sibling_child.id)).is_none());
        })
        .unwrap();

        cx.simulate_window_resize(view, size(px(1000.), px(640.)));
        cx.update_window(view, |_, window, app| {
            // The /btw dock may be open alongside this view, but opening it
            // does not create any child nor start an actual side agent.
            workspace.update(app, |ws, cx| ws.open_surface(Surface::SideChat, window, cx));
            window.render_frame(app);
            let grid = window.find("child-thread-grid").bounds();
            let a = window.find(card(9)).bounds();
            let b = window.find(card(8)).bounds();
            assert!(b.top() > a.top(), "cards wrap at narrow width: {a:?} {b:?}");
            for ix in 6..10 {
                let button = window.find(card(ix));
                assert!(button.visible());
                assert!(button.bounds().right() <= grid.right());
            }
            window.click("child-thread-toggle", app);
            assert_eq!(window.find("child-thread-toggle").expanded(), Some(false));
            assert!(window.try_find(card(9)).is_none());
            window.click("child-thread-toggle", app);
            assert_eq!(window.find("child-thread-toggle").expanded(), Some(true));
            window.click("child-thread-attention", app);
            assert!(window.try_find(card(9)).is_none());
            assert!(window.find(card(8)).visible());
            assert!(
                window.find(card(2)).visible(),
                "older blocked work isn't clipped"
            );
            let mut transitioned = children[9].clone();
            transitioned.status = ThreadStatus::NeedsApproval;
            workspace.update(app, |ws, cx| {
                ws.engine.store().update_thread(&transitioned).unwrap();
                ws.reload_projects();
                cx.notify();
            });
            window.render_frame(app);
            assert_eq!(
                window.find("child-thread-summary").label(),
                Some("3 need approval · 2 failed · 1 running · 4 idle"),
            );
            assert_eq!(
                window.find(card(9)).label(),
                Some(format!("Open {}, Needs approval", children[9].title).as_str())
            );
            window.click("child-thread-attention", app);
            window.click("child-thread-next", app);
            window.click("child-thread-next", app);
            assert!(window.try_find(card(9)).is_none());
            assert!(window.find(card(0)).visible());
            for _ in 0..110 {
                if window.find(card(0)).focused() == Some(true) {
                    break;
                }
                window.focus_next(app);
                window.render_frame(app);
            }
            assert_eq!(window.find(card(0)).focused(), Some(true));
            window.press("enter", app);
            assert_eq!(
                workspace.read(app).open.as_ref().unwrap().thread.id,
                children[0].id
            );
            assert!(
                window.try_find(card(9)).is_none(),
                "a child does not inherit its parent's list"
            );
            window.click("child-thread-parent", app);
            assert_eq!(
                workspace.read(app).open.as_ref().unwrap().thread.id,
                parent.id
            );
            workspace.update(app, |ws, cx| {
                ws.open_thread(&sibling.id, window, cx);
                ws.open_from_child_threads(&parent.id, &children[0].id, window, cx);
            });
            window.render_frame(app);
            let ws = workspace.read(app);
            assert_eq!(
                ws.open.as_ref().unwrap().thread.id,
                sibling.id,
                "stale card can't open a different chat"
            );
            assert!(window.find(card_id(&sibling_child.id)).visible());
            assert!(window.try_find(card(9)).is_none());
            assert!(ws.agents[ws.agent_ix].offline);
            assert!(ws.live.is_empty() && ws.preparing.is_empty() && ws.probing_models.is_empty());
            assert!(ws.side_chats.is_empty());
        })
        .unwrap();
    }
}

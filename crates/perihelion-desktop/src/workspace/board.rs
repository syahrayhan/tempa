//! The board groups visible chats by attention and activity across projects.
//! Acknowledging a failed run clears its alert, not the failure.

use super::*;
use crate::motion::Row;

/// A column of the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BoardColumn {
    NeedsYou,
    Working,
    Failed,
    Idle,
}

impl BoardColumn {
    pub(super) const ALL: [BoardColumn; 4] = [
        BoardColumn::NeedsYou,
        BoardColumn::Working,
        BoardColumn::Failed,
        BoardColumn::Idle,
    ];

    pub(super) fn title(self) -> &'static str {
        match self {
            BoardColumn::NeedsYou => "Needs you",
            BoardColumn::Working => "Working",
            BoardColumn::Failed => "Failed",
            BoardColumn::Idle => "Idle",
        }
    }
}

/// Attention can move a card between lanes, but must not change its status label.
fn board_placement(
    status: ThreadStatus,
    attention: Option<&'static str>,
    snoozed: bool,
) -> Option<(BoardColumn, &'static str)> {
    if snoozed {
        return None;
    }
    Some(match status {
        ThreadStatus::Archived => return None,
        ThreadStatus::Running => (BoardColumn::Working, "Agent running"),
        ThreadStatus::NeedsApproval => (BoardColumn::NeedsYou, "Needs approval"),
        ThreadStatus::Failed if attention.is_some() => (BoardColumn::NeedsYou, "Failed"),
        ThreadStatus::Failed => (BoardColumn::Failed, "Failed"),
        ThreadStatus::Idle => match attention {
            Some(reason) => (BoardColumn::NeedsYou, reason),
            None => (BoardColumn::Idle, "Idle"),
        },
    })
}

/// Identities captured at render time, checked again after switching threads.
#[derive(Clone, PartialEq, Eq, Debug)]
enum BoardTarget {
    Approval {
        generation: u64,
        run: perihelion_core::RunId,
        session: String,
        request: String,
    },
    Failure {
        run: perihelion_core::RunId,
        item: ItemId,
    },
}

impl BoardTarget {
    fn label(&self) -> &'static str {
        match self {
            Self::Approval { .. } => "View approval request",
            Self::Failure { .. } => "View failure",
        }
    }
}

/// One card.
struct BoardCard {
    thread_id: ThreadId,
    title: String,
    detail: String,
    updated_at: i64,
    target: Option<BoardTarget>,
}

impl Workspace {
    /// Shows or hides the board.
    pub(super) fn toggle_board(&mut self, cx: &mut Context<Self>) {
        self.panel = if self.panel == Panel::Board {
            Panel::Chat
        } else {
            self.refresh_board_failures();
            Panel::Board
        };
        cx.notify();
    }

    pub(super) fn refresh_board_failures(&mut self) {
        self.board_failures = self
            .engine
            .store()
            .board_failure_targets()
            .unwrap_or_default();
    }

    fn approval_target(&self, thread: &ThreadId) -> Option<BoardTarget> {
        self.live
            .values()
            .find_map(|live| Self::live_approval(thread, live))
    }

    fn live_approval(thread: &ThreadId, live: &Live) -> Option<BoardTarget> {
        if live.thread_id != *thread {
            return None;
        }
        let rec = live.recorder.as_ref()?;
        let pending = rec
            .permissions()
            .find(|pending| !live.answered.contains(&pending.request_id))?;
        if live.native.as_ref() != Some(&pending.session_id)
            && !rec.is_subagent(&pending.session_id)
        {
            return None;
        }
        Some(BoardTarget::Approval {
            generation: live.generation,
            run: rec.run_id().clone(),
            session: pending.session_id.clone(),
            request: pending.request_id.clone(),
        })
    }

    fn open_activity(
        &mut self,
        thread: &ThreadId,
        target: Option<&BoardTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_thread_inner(thread, target.is_none(), window, cx);
        let Some(open) = self.open.as_ref().filter(|o| &o.thread.id == thread) else {
            return;
        };
        let Some(target) = target else {
            return;
        };
        let row = match target {
            BoardTarget::Approval { request, .. }
                if open.thread.status == ThreadStatus::NeedsApproval
                    && open
                        .permission
                        .as_ref()
                        .is_some_and(|p| &p.request_id == request)
                    && open
                        .running
                        .as_ref()
                        .and_then(|key| self.live.get(key))
                        .and_then(|live| Self::live_approval(thread, live))
                        .as_ref()
                        == Some(target) =>
            {
                // The live prompt is first in the footer row. Never focus its decision buttons.
                Some(
                    open.transcript
                        .sync(open, &self.transcript_scroll)
                        .entries
                        .len(),
                )
            }
            BoardTarget::Failure { run, item }
                if open.thread.status == ThreadStatus::Failed
                    && self
                        .engine
                        .store()
                        .latest_run(thread)
                        .ok()
                        .flatten()
                        .is_some_and(|r| {
                            &r.id == run && r.status == perihelion_core::RunStatus::Failed
                        }) =>
            {
                open.items
                    .iter()
                    .position(|i| {
                        &i.id == item
                            && &i.thread_id == thread
                            && i.run_id.as_ref() == Some(run)
                            && i.kind == ItemKind::Error
                            && i.status == ItemStatus::Failed
                            && i.run_status == Some(perihelion_core::RunStatus::Failed)
                    })
                    .map(|ix| {
                        open.transcript
                            .sync(open, &self.transcript_scroll)
                            .row_for(ix)
                    })
            }
            _ => None,
        };
        if let Some(row) = row {
            self.transcript_scroll
                .set_follow_mode(gpui_kit::FollowMode::Normal);
            self.transcript_scroll.scroll_to(gpui_kit::ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
        } else {
            self.notice =
                Some("That activity is no longer available. Showing the chat instead.".into());
        }
        cx.notify();
    }

    fn board_cards(&self) -> Vec<(BoardColumn, BoardCard)> {
        let reasons: HashMap<ThreadId, &'static str> = self
            .threads_needing_you()
            .into_iter()
            .map(|(thread, _, reason)| (thread.id.clone(), reason))
            .collect();
        let mut cards = Vec::new();
        for entry in &self.projects {
            for thread in entry
                .threads
                .iter()
                .filter(|thread| !self.is_unsent(thread))
            {
                let reason = reasons.get(&thread.id).copied();
                let Some((column, status)) =
                    board_placement(thread.status, reason, self.is_snoozed(thread))
                else {
                    continue;
                };
                let place = if thread.worktree_path.is_some() {
                    "worktree"
                } else {
                    "project folder"
                };
                let detail = format!("{status} · {} · {place}", entry.project.name);
                cards.push((
                    column,
                    BoardCard {
                        thread_id: thread.id.clone(),
                        title: if thread.title.is_empty() {
                            UNTITLED.to_owned()
                        } else {
                            thread.title.clone()
                        },
                        detail,
                        updated_at: thread.updated_at,
                        target: match thread.status {
                            ThreadStatus::NeedsApproval => self.approval_target(&thread.id),
                            ThreadStatus::Failed => {
                                self.board_failures.get(&thread.id).map(|(run, item)| {
                                    BoardTarget::Failure {
                                        run: run.clone(),
                                        item: item.clone(),
                                    }
                                })
                            }
                            _ => None,
                        },
                    },
                ));
            }
        }
        cards.sort_by_key(|card| std::cmp::Reverse(card.1.updated_at));
        cards
    }

    pub(super) fn render_board(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let cards = self.board_cards();
        let open_id = self.open.as_ref().map(|open| open.thread.id.clone());
        // An empty Failed lane would take space from the three usual lanes.
        let visible = BoardColumn::ALL.into_iter().filter(|column| {
            *column != BoardColumn::Failed || cards.iter().any(|(lane, _)| lane == column)
        });
        let columns = visible.map(|column| {
            let in_column: Vec<&BoardCard> = cards
                .iter()
                .filter(|(c, _)| *c == column)
                .map(|(_, card)| card)
                .collect();
            let count = in_column.len();
            let items = in_column.into_iter().map(|card| {
                let id = card.thread_id.clone();
                let target = card.target.clone();
                let selected = open_id.as_ref() == Some(&card.thread_id);
                Row::new(
                    v_flex(),
                    SharedString::from(format!("board-{}", card.thread_id)),
                    palette.surface,
                    palette.inset,
                )
                .p_3()
                .gap_1()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(if selected { palette.accent } else { border })
                .cursor_pointer()
                .child(div().text_sm().truncate().child(card.title.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(card.detail.clone()),
                )
                .when_some(target.as_ref(), |row, target| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(palette.accent)
                            .child(target.label()),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_activity(&id, target.as_ref(), window, cx);
                }))
            });
            v_flex()
                .flex_1()
                .min_w_0()
                .max_h_full()
                .p_3()
                .gap_2p5()
                .rounded(crate::theme::layout::radius_lg())
                .bg(palette.inset)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().font_medium().child(column.title()))
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(palette.surface)
                                .text_xs()
                                .text_color(muted)
                                .child(count.to_string()),
                        ),
                )
                .child(
                    v_flex()
                        .id(SharedString::from(format!("board-col-{}", column.title())))
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .overflow_y_scroll()
                        .children(items)
                        .when(count == 0, |this| {
                            this.child(div().text_xs().text_color(muted).child("Nothing here."))
                        }),
                )
        });
        v_flex()
            .size_full()
            .child(
                theme::layout::panel_header(cx)
                    .justify_between()
                    .child(div().text_sm().font_medium().child("Board"))
                    .child(
                        Button::new("board-close")
                            .ghost()
                            .small()
                            .label("Back to chat")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_board(cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .p_6()
                    .gap_5()
                    .items_start()
                    .children(columns),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_separate_attention_from_run_state() {
        use BoardColumn as Lane;
        use ThreadStatus::*;

        for (status, attention, expected) in [
            (Archived, Some("Failed"), None),
            (Running, None, Some((Lane::Working, "Agent running"))),
            (
                NeedsApproval,
                None,
                Some((Lane::NeedsYou, "Needs approval")),
            ),
            (Idle, None, Some((Lane::Idle, "Idle"))),
            (
                Idle,
                Some("Check fails"),
                Some((Lane::NeedsYou, "Check fails")),
            ),
            (
                Idle,
                Some("Queue paused"),
                Some((Lane::NeedsYou, "Queue paused")),
            ),
            (
                Idle,
                Some("Done, not seen yet"),
                Some((Lane::NeedsYou, "Done, not seen yet")),
            ),
            (Failed, Some("Failed"), Some((Lane::NeedsYou, "Failed"))),
            (Failed, None, Some((Lane::Failed, "Failed"))),
        ] {
            assert_eq!(board_placement(status, attention, false), expected);
            assert_eq!(board_placement(status, attention, true), None);
        }
    }

    #[gpui_kit::test]
    fn opening_a_failed_card_clears_attention_not_the_outcome(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, test::TestWindowExt as _};

        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let mut failed = engine
            .create_thread(&project.id, "Failed fixture", Isolation::ProjectRoot)
            .unwrap();
        failed.status = ThreadStatus::Failed;
        engine.store().update_thread(&failed).unwrap();
        let other = engine
            .create_thread(&project.id, "Other fixture", Isolation::ProjectRoot)
            .unwrap();
        // Keep the fixture offline, independent of the user's installed agents.
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }

        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = workspace.unwrap();
        macro_rules! frame {
            ($window:ident, $app:ident, $body:block) => {{
                cx.run_until_parked();
                cx.update_window(frame.into(), |_, $window, $app| {
                    $window.render_frame($app);
                    $body
                })
                .unwrap()
            }};
        }
        let card_id = SharedString::from(format!("board-{}", failed.id));
        let placement = |ws: &Workspace| {
            ws.board_cards()
                .into_iter()
                .find(|(_, card)| card.thread_id == failed.id)
                .map(|(lane, card)| (lane, card.detail))
        };
        let detail = format!("Failed · {} · project folder", project.name);
        frame!(window, app, {
            app.set_reduce_motion(true);
            workspace.update(app, |ws, cx| {
                ws.open_thread(&other.id, window, cx);
                ws.mark_unseen(&failed.id, cx);
                ws.toggle_board(cx);
                assert_eq!(placement(ws), Some((BoardColumn::NeedsYou, detail.clone())));
            });
        });
        frame!(window, app, {
            window
                .within("board-col-Needs you")
                .click(card_id.clone(), app);
        });
        frame!(window, app, {
            workspace.update(app, |ws, cx| {
                assert!(ws.panel == Panel::Chat);
                assert_eq!(ws.open.as_ref().unwrap().thread.id, failed.id);
                assert!(!ws.unseen.contains(&failed.id));
                ws.toggle_board(cx);
                assert_eq!(placement(ws), Some((BoardColumn::Failed, detail.clone())));
            });
        });
        frame!(window, app, {
            assert!(
                window
                    .within("board-col-Failed")
                    .try_find(card_id.clone())
                    .is_some()
            );
            workspace.update(app, |ws, cx| ws.snooze_thread(&failed.id, None, cx));
        });
        frame!(window, app, {
            assert!(window.try_find(card_id.clone()).is_none());
            workspace.update(app, |ws, cx| {
                ws.wake_thread(&failed.id, cx);
                assert_eq!(placement(ws), Some((BoardColumn::Failed, detail)));
                assert_eq!(
                    ws.engine.thread_view(&failed.id).unwrap().thread.status,
                    ThreadStatus::Failed
                );
            });
        });
        frame!(window, app, {
            assert!(
                window
                    .within("board-col-Failed")
                    .try_find(card_id)
                    .is_some()
            );
        });
    }
}

#[cfg(test)]
mod event_tests;

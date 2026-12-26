//! Compacts an idle Claude chat with `/compact`, as T3 Code does: shortly
//! before its prompt cache expires, or before the first message after the user
//! comes back. It never runs into a turn, a question, a queued message or a
//! draft, and once per idle time.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use gpui_kit::base::TestSupportExt as _;
use perihelion_core::{RunStatus, ThreadStatus, now_ms};
use perihelion_engine::{
    COMPACT_COMMAND, IDLE_COMPACTION_DETAIL_KEY, IdleCheck, IdleClaudeChat, IdleCompaction,
    claude_config_dir, idle_compaction_for,
};

use super::ci::session_hint;
use super::drafts::{ComposerDraft, TurnMessage};
use super::util::{TurnTarget, compact};
use super::*;

const TICK: Duration = Duration::from_secs(2);
/// How often the chats are looked at again; a newly opened one is looked at at once.
const EVERY: Duration = Duration::from_secs(20);
/// The longest a prompt cache lives, with slack: older chats have none left.
const RECENT_MS: i64 = 70 * 60_000;

#[derive(Default)]
pub(super) struct IdleCompactions {
    checked: Option<(Option<ThreadId>, Instant)>,
    /// The open chat whose cache is gone, offered a compaction before sending.
    offer: Option<Offer>,
    /// Chats whose next message goes with the full history, as the user asked.
    kept: HashSet<ThreadId>,
    /// Runs already compacted or tried.
    done: HashSet<(ThreadId, u32)>,
    /// Chats whose running turn is a compaction, which ends without an alert.
    running: HashSet<ThreadId>,
}

#[derive(PartialEq)]
struct Offer {
    thread: ThreadId,
    chat: IdleClaudeChat,
}

impl IdleCompactions {
    /// A turn begins on `thread`: what was offered there is stale.
    pub(super) fn note_turn(&mut self, thread: &ThreadId, compaction: bool) {
        if compaction {
            self.running.insert(thread.clone());
        } else {
            self.running.remove(thread);
        }
        self.offer.take_if(|offer| offer.thread == *thread);
        self.kept.remove(thread);
    }

    /// Whether the turn that just ended on `thread` was a compaction.
    pub(super) fn finished(&mut self, thread: &ThreadId) -> bool {
        self.running.remove(thread)
    }

    fn toggle_keep(&mut self, thread: &ThreadId) {
        if !self.kept.remove(thread) {
            self.kept.insert(thread.clone());
        }
    }
}

/// The line in place of the `/compact` message Perihelion sent itself.
pub(super) fn marker(item: &Item, cx: &App) -> Option<AnyElement> {
    let why = item.detail.as_ref()?.get(IDLE_COMPACTION_DETAIL_KEY)?;
    let why: IdleCompaction = serde_json::from_value(why.clone()).ok()?;
    let early = why == IdleCompaction::BeforeCacheExpires;
    let label = match item.run_status {
        Some(RunStatus::Completed) if early => "Auto-compacted before cache expiry",
        Some(RunStatus::Completed) => "Context compacted before sending",
        Some(RunStatus::Failed | RunStatus::Interrupted) => "Compaction didn't finish",
        _ if early => "Compacting before the cache expires\u{2026}",
        _ => "Compacting\u{2026}",
    };
    let line = || div().flex_1().h(px(1.)).bg(cx.theme().border);
    Some(
        h_flex()
            .id("idle-compaction")
            .test_support()
            .w_full()
            .py_1()
            .gap_2()
            .text_xs()
            .text_color(theme::palette(cx).text_secondary)
            .child(line())
            .child(Icon::new(IconName::Minimize2).xsmall())
            .child(label)
            .child(line())
            .into_any_element(),
    )
}

impl Workspace {
    pub(super) fn start_idle_compaction_clock(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let checked = this.update_in(cx, |this, window, cx| {
                    this.check_idle_chats(window, cx);
                });
                if checked.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn check_idle_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        let fresh =
            |(seen, at): &(Option<ThreadId>, Instant)| *seen == open && at.elapsed() < EVERY;
        if self.idle_compaction.checked.as_ref().is_some_and(fresh) {
            return;
        }
        self.idle_compaction.checked = Some((open.clone(), Instant::now()));
        let config_dirs: BTreeMap<String, PathBuf> = self
            .agents
            .iter()
            .filter(|agent| agent.provider == "claude-code")
            .filter_map(|agent| Some((agent.provider_scope(), claude_config_dir(&agent.launch)?)))
            .collect();
        if config_dirs.is_empty() {
            return;
        }
        let since = now_ms() - RECENT_MS;
        let ids: Vec<ThreadId> = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .filter(|thread| open.as_ref() == Some(&thread.id) || thread.updated_at >= since)
            .filter(|thread| self.can_compact(thread))
            .map(|thread| thread.id.clone())
            .collect();
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let checks = cx
                .background_spawn(async move {
                    let now = now_ms();
                    ids.into_iter()
                        .filter_map(|id| {
                            match engine.check_idle_compaction(&id, &config_dirs, now) {
                                Ok(check) => Some((id, check?)),
                                Err(error) => {
                                    log::warn!("checking an idle chat: {error}");
                                    None
                                }
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.apply_idle_checks(checks, window, cx);
            });
        })
        .detach();
    }

    fn apply_idle_checks(
        &mut self,
        checks: Vec<(ThreadId, IdleCheck)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.open.as_ref().map(|open| &open.thread.id);
        let offer = checks
            .iter()
            .find(|(id, check)| check.cold && open == Some(id))
            .map(|(id, check)| Offer {
                thread: id.clone(),
                chat: check.chat.clone(),
            });
        if offer != self.idle_compaction.offer {
            self.idle_compaction.offer = offer;
            cx.notify();
        }
        for (id, check) in checks.into_iter().filter(|(_, check)| check.due) {
            let Some(thread) = self.listed(&id).cloned() else {
                continue;
            };
            let done = self
                .idle_compaction
                .done
                .contains(&(id.clone(), check.chat.run));
            // The user may have written while the files were read.
            if !done && self.may_compact_unasked(&thread, cx) {
                let why = IdleCompaction::BeforeCacheExpires;
                self.compact_idle(&thread, &check.chat, why, window, cx);
            }
        }
    }

    /// No turn, question, queued message or planned turn on `thread`.
    fn can_compact(&self, thread: &Thread) -> bool {
        let id = &thread.id;
        thread.status == ThreadStatus::Idle
            && !self.thread_busy(id)
            && !self.queue.has(id)
            && !self.resumes.get(id).is_some_and(|resume| !resume.fired)
            && !matches!(self.checks.get(id), Some(checks::CheckView::Running))
            && !self.goals.get(id).is_some_and(|goal| !goal.paused)
    }

    /// Without the user asking, also not in a chat put away, in a subagent's
    /// chat, or where something is being written.
    fn may_compact_unasked(&self, thread: &Thread, cx: &App) -> bool {
        let id = &thread.id;
        let flags = self.thread_flags(thread);
        let subagent = thread.parent_thread_id.is_some() && thread.forked_from_item_id.is_none();
        let writing = self
            .drafts
            .get(id)
            .is_some_and(ComposerDraft::says_something)
            || (self.open.as_ref().is_some_and(|open| open.thread.id == *id)
                && (self.current_draft(cx).says_something()
                    || self.recording()
                    || self.holding_send()));
        self.can_compact(thread) && !flags.settled && !flags.snoozed && !subagent && !writing
    }

    /// The agent the chat would send with, when it is still the one whose
    /// session is to be compacted.
    fn compaction_target(
        &self,
        thread: &Thread,
        chat: &IdleClaudeChat,
    ) -> Option<(TurnTarget, AgentChoice)> {
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == thread.id);
        let (choice, model, options) = if open {
            let options = self.selected_options.iter();
            (
                self.agents.get(self.agent_ix)?.clone(),
                self.selected_model.clone(),
                options.map(|(k, v)| (k.clone(), v.clone())).collect(),
            )
        } else {
            let hint = session_hint(&self.engine, &thread.id)?;
            let (hint, options) = match self.saved_chat_pick(&thread.id) {
                Some(saved) => (
                    (saved.agent_id, saved.model.unwrap_or_default()),
                    saved.options.into_iter().collect(),
                ),
                None => (hint, Vec::new()),
            };
            let (choice, model) = self.agent_for(&thread.project_id, Some(hint))?;
            (choice, model, options)
        };
        if choice.provider_scope() != chat.scope
            || *model.as_ref().unwrap_or(&choice.model) != chat.model
        {
            return None;
        }
        let workdir = self
            .engine
            .workdir(thread)
            .ok()
            .filter(|dir| dir.is_dir())?;
        let target = TurnTarget {
            thread_id: thread.id.clone(),
            workdir,
            model,
            options,
        };
        Some((target, choice))
    }

    fn compaction_off(&self, chat: &IdleClaudeChat) -> bool {
        idle_compaction_for(&self.settings, &chat.scope) == IdleCompaction::Off
    }

    /// The compaction offered on `thread`, while the setting still allows it.
    fn offered(&self, thread: &ThreadId) -> Option<&IdleClaudeChat> {
        let offer = self.idle_compaction.offer.as_ref()?;
        (offer.thread == *thread && !self.compaction_off(&offer.chat)).then_some(&offer.chat)
    }

    /// The offered compaction, unless the user keeps the history.
    fn accepted(&self, thread: &ThreadId) -> Option<&IdleClaudeChat> {
        let kept = self.idle_compaction.kept.contains(thread);
        self.offered(thread).filter(|_| !kept)
    }

    fn compact_idle(
        &mut self,
        thread: &Thread,
        chat: &IdleClaudeChat,
        why: IdleCompaction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // "Never" may have been chosen since the chat was looked at.
        if self.compaction_off(chat) {
            return false;
        }
        let Some((target, choice)) = self.compaction_target(thread, chat) else {
            return false;
        };
        self.idle_compaction
            .done
            .insert((thread.id.clone(), chat.run));
        // Nobody asked for this turn, so a refusal is not worth a notice.
        let notice = self.notice.clone();
        let message = TurnMessage::Compact(why);
        let started = self.launch_turn(target, choice, message, Vec::new(), window, cx);
        if !started {
            self.idle_compaction.finished(&thread.id);
            self.notice = notice;
        }
        started
    }

    /// Sends `/compact` first when the open chat was offered it; `draft` then
    /// waits in the queue. `false` leaves the sending to the caller.
    pub(super) fn compact_before_send(
        &mut self,
        draft: &ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return false;
        };
        let Some(chat) = self.accepted(&id).cloned() else {
            return false;
        };
        let Some(thread) = self.listed(&id).cloned() else {
            return false;
        };
        if draft.text.trim().starts_with(COMPACT_COMMAND)
            || self.fresh_session_due(&id)
            || !self.can_compact(&thread)
            || !self.compact_idle(&thread, &chat, IdleCompaction::OnReturn, window, cx)
        {
            return false;
        }
        self.queue.resume(&id);
        self.queue.push_draft(id, draft.clone());
        self.scroll_anim = None;
        self.transcript_scroll
            .set_follow_mode(gpui_kit::FollowMode::Tail);
        true
    }

    /// "Compact 250.0k" by the send button; a click keeps the history instead.
    pub(super) fn render_compaction_chip(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        let chat = self.offered(&open.thread.id)?;
        if open.running.is_some() {
            return None;
        }
        let tokens = compact(chat.used_tokens.into());
        let keep = self.idle_compaction.kept.contains(&open.thread.id);
        let id = open.thread.id.clone();
        let (word, tip) = if keep {
            (
                "Keep",
                format!("Next send keeps all {tokens} tokens. Click to compact first."),
            )
        } else {
            (
                "Compact",
                format!("Next send compacts {tokens} tokens first. Click to keep full history."),
            )
        };
        Some(
            Button::new("compact-before-send")
                .ghost()
                .small()
                .icon(IconName::Minimize2)
                .label(format!("{word} {tokens}"))
                .selected(!keep)
                .toggled(!keep)
                .accessibility_label(format!("Compact {tokens} tokens of history before sending"))
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.idle_compaction.toggle_keep(&id);
                    cx.notify();
                })),
        )
    }

    /// The send button's tooltip while sending compacts first.
    pub(super) fn compaction_send_hint(&self, open: &OpenThread) -> Option<String> {
        let chat = self.accepted(&open.thread.id)?;
        let tokens = compact(chat.used_tokens.into());
        open.running
            .is_none()
            .then(|| format!("Summarize {tokens} tokens of history, then send"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext};
    use perihelion_core::{ItemKind, ThreadStatus};
    use perihelion_engine::{IDLE_COMPACTION_DETAIL_KEY, IdleCheck, IdleClaudeChat};

    use super::super::shortcuts::tests::window_with_chats;

    #[gpui_kit::test]
    fn an_offered_compaction_goes_before_the_message(cx: &mut TestAppContext) {
        // The agent answers from its own thread.
        cx.executor().allow_parking();
        let (ws, window, ids, _dirs) = window_with_chats(cx, &["Long"]);
        let id = ids[0].clone();
        // The demo agent answers on its own thread.
        let wait = |cx: &mut TestAppContext| {
            for _ in 0..500 {
                cx.run_until_parked();
                let idle = ws.read_with(cx, |ws, _| {
                    let thread = ws.listed(&id);
                    thread.is_some_and(|t| t.status == ThreadStatus::Idle) && !ws.queue.has(&id)
                });
                if idle && !ws.read_with(cx, |ws, _| ws.thread_busy(&id)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the turn did not end");
        };
        let say = |cx: &mut TestAppContext, words: &str| {
            cx.update_window(window, |_, window, app| {
                ws.update(app, |ws, cx| {
                    ws.composer
                        .update(cx, |state, cx| state.set_value(words, window, cx));
                    assert!(ws.send(window, cx));
                });
            })
            .unwrap();
            wait(cx);
        };
        cx.update_window(window, |_, window, app| {
            ws.update(app, |ws, cx| {
                ws.open_thread(&id, window, cx);
                ws.agent_ix = ws
                    .agents
                    .iter()
                    .position(|a| a.offline && a.available)
                    .unwrap();
            });
        })
        .unwrap();
        cx.run_until_parked();
        say(cx, "First");
        // The demo session stands in for a large, cold Claude one.
        ws.update(cx, |ws, cx| {
            let session = ws.engine.store().latest_run(&id).unwrap().unwrap();
            let agent = ws.agents[ws.agent_ix].clone();
            let chat = IdleClaudeChat {
                run: session.ordinal,
                finished_at: 0,
                used_tokens: 250_000,
                model: ws.selected_model.clone().unwrap_or(agent.model.clone()),
                scope: agent.provider_scope(),
                native_session_id: "session".into(),
            };
            let thread = ws.listed(&id).unwrap().clone();
            assert!(ws.may_compact_unasked(&thread, cx));
            ws.queue.push_draft(id.clone(), Default::default());
            assert!(!ws.may_compact_unasked(&thread, cx));
            ws.queue = Default::default();
            let check = IdleCheck {
                chat,
                due: false,
                cold: true,
            };
            ws.idle_compaction.offer = Some(super::Offer {
                thread: id.clone(),
                chat: check.chat,
            });
        });
        say(cx, "Second");
        // The queued message went when the compaction ended.
        ws.read_with(cx, |ws, _| {
            let items = ws.engine.thread_view(&id).unwrap().items;
            let sent: Vec<(&str, bool)> = items
                .iter()
                .filter(|item| item.kind == ItemKind::UserMessage)
                .map(|item| {
                    let why = item
                        .detail
                        .as_ref()
                        .and_then(|detail| detail.get(IDLE_COMPACTION_DETAIL_KEY));
                    (item.text.as_str(), why.is_some())
                })
                .collect();
            assert_eq!(
                sent,
                [("First", false), ("/compact", true), ("Second", false)]
            );
            assert!(ws.idle_compaction.offer.is_none());
        });

        // An offer made before "Never" was chosen compacts nothing.
        ws.update(cx, |ws, _| {
            let chat = IdleClaudeChat {
                run: ws.engine.store().latest_run(&id).unwrap().unwrap().ordinal,
                finished_at: 0,
                used_tokens: 250_000,
                model: ws
                    .selected_model
                    .clone()
                    .unwrap_or_else(|| ws.agents[ws.agent_ix].model.clone()),
                scope: ws.agents[ws.agent_ix].provider_scope(),
                native_session_id: "session".into(),
            };
            ws.idle_compaction.offer = Some(super::Offer {
                thread: id.clone(),
                chat,
            });
            assert!(ws.accepted(&id).is_some());
            ws.settings.idle_compaction = perihelion_engine::IdleCompaction::Off;
            assert!(ws.offered(&id).is_none());
        });
        say(cx, "Third");
        ws.read_with(cx, |ws, _| {
            let items = ws.engine.thread_view(&id).unwrap().items;
            let compactions = items.iter().filter(|item| item.text == "/compact");
            assert_eq!(compactions.count(), 1);
        });
    }

    #[gpui_kit::test]
    fn keep_is_remembered_after_visiting_another_chat(cx: &mut TestAppContext) {
        let (ws, window, ids, _dirs) = window_with_chats(cx, &["Long", "Other"]);
        let check = || IdleCheck {
            chat: IdleClaudeChat {
                run: 1,
                finished_at: 0,
                used_tokens: 250_000,
                model: "opus".into(),
                scope: "claude-code".into(),
                native_session_id: "session".into(),
            },
            due: false,
            cold: true,
        };
        cx.update_window(window, |_, window, app| {
            ws.update(app, |ws, cx| {
                let mut look = |ws: &mut super::Workspace, open: usize, window: &mut _| {
                    ws.open_thread(&ids[open], window, cx);
                    let checks = vec![(ids[0].clone(), check())];
                    ws.apply_idle_checks(checks, window, cx);
                };
                look(ws, 0, window);
                assert!(ws.accepted(&ids[0]).is_some());
                ws.idle_compaction.toggle_keep(&ids[0]);
                look(ws, 1, window);
                assert!(ws.offered(&ids[0]).is_none());
                look(ws, 0, window);
                assert!(ws.offered(&ids[0]).is_some());
                assert!(ws.accepted(&ids[0]).is_none(), "still kept");
                // Until its next turn.
                ws.idle_compaction.note_turn(&ids[0], false);
                look(ws, 0, window);
                assert!(ws.accepted(&ids[0]).is_some());
            });
        })
        .unwrap();
    }
}

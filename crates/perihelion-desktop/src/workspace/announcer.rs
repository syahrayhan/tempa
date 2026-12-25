//! The open chat for a screen reader: two polite live regions, and the status
//! the window title can start with.

use super::*;
use gpui_kit::Task;
use gpui_kit::component::live_region::LiveRegion;
use perihelion_engine::{Activity, Announcer, TurnStatus};
use std::time::Instant;

/// Long enough for a screen reader to finish a short label before the next one.
const GAP: Duration = Duration::from_secs(2);
/// A message is heard in full before a step may replace it.
const HOLD_PER_CHARACTER: Duration = Duration::from_millis(50);
const HOLD_MAX: Duration = Duration::from_secs(15);
/// What was said leaves the region, so reading the window doesn't find it.
const CLEAR_AFTER: Duration = Duration::from_secs(7);

/// What one live region holds.
#[derive(Default)]
struct Spoken {
    text: SharedString,
    clearing: Option<Task<()>>,
}

impl Spoken {
    fn say(
        &mut self,
        text: SharedString,
        region: fn(&mut Voice) -> &mut Spoken,
        cx: &mut Context<Workspace>,
    ) {
        // A write that leaves the text as it was is not read, so a repeat gets
        // a trailing no-break space, as in T3 Code.
        self.text = if self.text == text {
            format!("{text}\u{a0}").into()
        } else {
            text
        };
        self.clearing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLEAR_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                region(&mut this.voice).text = SharedString::default();
                cx.notify();
            });
        }));
    }
}

#[derive(Default)]
pub(super) struct Voice {
    announcer: Announcer,
    /// What each region holds. Status has its own, so "Needs approval" landing
    /// a moment after a message doesn't replace it unheard.
    status: Spoken,
    detail: Spoken,
    quiet_until: Option<Instant>,
    /// A step waiting its turn; a newer one replaces it.
    waiting: Option<Task<()>>,
}

impl Workspace {
    /// The open chat and what it is doing.
    pub(super) fn open_turn_status(&self) -> Option<(&Thread, TurnStatus)> {
        let open = self.open.as_ref()?;
        let id = &open.thread.id;
        // The open chat's own copy is not refreshed while a turn runs.
        let thread = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == *id)
            .unwrap_or(&open.thread);
        let status = if thread.status == ThreadStatus::NeedsApproval || open.permission.is_some() {
            TurnStatus::Approval
        } else if thread.status == ThreadStatus::Running || self.preparing.contains(id) {
            TurnStatus::Working
        } else {
            TurnStatus::Idle
        };
        Some((thread, status))
    }

    /// Updates what the live regions hold. Silent while the chat is not on
    /// screen.
    pub(super) fn announce(&mut self, cx: &mut Context<Self>) {
        let mut voice = std::mem::take(&mut self.voice);
        let before = (voice.status.text.clone(), voice.detail.text.clone());
        let now = cx.background_executor().now();
        match (self.open_turn_status(), &self.open) {
            (Some((thread, status)), Some(open)) if self.panel == Panel::Chat => {
                let heard = voice.announcer.update(&Activity {
                    thread: &open.thread.id,
                    level: self.settings.screen_reader_announcements,
                    status,
                    request: open.permission.as_ref().map(|p| p.request_id.as_str()),
                    failed: thread.status == ThreadStatus::Failed,
                    items: &open.items,
                });
                if heard.reset {
                    (voice.status, voice.detail) = Default::default();
                    voice.quiet_until = None;
                }
                if heard.no_step {
                    voice.waiting = None;
                }
                if let Some(text) = heard.messages {
                    let hold = HOLD_PER_CHARACTER
                        .saturating_mul(text.chars().count() as u32)
                        .clamp(GAP, HOLD_MAX);
                    voice.quiet_until = Some(now + hold);
                    voice.detail.say(text.into(), |v| &mut v.detail, cx);
                } else if let Some(text) = heard.status {
                    voice.status.say(text.into(), |v| &mut v.status, cx);
                    voice.quiet_until = voice.quiet_until.max(Some(now + GAP));
                }
                if let Some(step) = heard.step {
                    let step = SharedString::from(step);
                    match voice.quiet_until.filter(|until| *until > now) {
                        None => {
                            voice.waiting = None;
                            voice.detail.say(step, |v| &mut v.detail, cx);
                            voice.quiet_until = Some(now + GAP);
                        }
                        Some(until) => {
                            voice.waiting = Some(cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(until - now).await;
                                let _ = this.update(cx, |this, cx| {
                                    this.voice.detail.say(step, |v| &mut v.detail, cx);
                                    this.voice.quiet_until =
                                        Some(cx.background_executor().now() + GAP);
                                    cx.notify();
                                });
                            }));
                        }
                    }
                }
            }
            _ => {
                voice.announcer.clear();
                voice.waiting = None;
                (voice.status, voice.detail) = Default::default();
            }
        }
        let changed = before != (voice.status.text.clone(), voice.detail.text.clone());
        self.voice = voice;
        if changed {
            cx.notify();
        }
    }

    pub(super) fn render_announcements(&self) -> [LiveRegion; 2] {
        [
            ("chat-announcement", &self.voice.status.text),
            ("chat-announcement-detail", &self.voice.detail.text),
        ]
        .map(|(id, text)| {
            LiveRegion::new(id, text.clone())
                .absolute()
                .size_0()
                .overflow_hidden()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::shortcuts::tests::window_with_chats;

    #[gpui_kit::test]
    fn the_open_chat_is_announced_and_nothing_while_it_is_not_on_screen(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let mut heard = |status: ThreadStatus, panel: Panel| {
            cx.update_window(window, |_, _, app| {
                owner.update(app, |view, cx| {
                    view.panel = panel;
                    for entry in &mut view.projects {
                        for thread in &mut entry.threads {
                            thread.status = status;
                        }
                    }
                    cx.notify();
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|app| owner.read(app).voice.status.text.to_string())
        };
        assert_eq!(heard(ThreadStatus::Idle, Panel::Chat), "");
        assert_eq!(heard(ThreadStatus::Running, Panel::Chat), "Working");
        assert_eq!(heard(ThreadStatus::Idle, Panel::Chat), "Done");
        assert_eq!(heard(ThreadStatus::Running, Panel::Settings), "");
        // Coming back is a first look, so what happened meanwhile is not read.
        assert_eq!(heard(ThreadStatus::Running, Panel::Chat), "");
        assert_eq!(heard(ThreadStatus::Failed, Panel::Chat), "Failed");
    }

    #[gpui_kit::test]
    fn a_second_approval_is_a_new_write_and_the_region_clears(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let heard = |cx: &mut gpui_kit::TestAppContext, status: ThreadStatus| {
            cx.update_window(window, |_, _, app| {
                owner.update(app, |view, cx| {
                    view.panel = Panel::Chat;
                    for entry in &mut view.projects {
                        for thread in &mut entry.threads {
                            thread.status = status;
                        }
                    }
                    cx.notify();
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update(|app| owner.read(app).voice.status.text.to_string())
        };
        heard(cx, ThreadStatus::Running);
        assert_eq!(heard(cx, ThreadStatus::NeedsApproval), "Needs approval");
        heard(cx, ThreadStatus::Running);
        assert_eq!(
            heard(cx, ThreadStatus::NeedsApproval),
            "Needs approval\u{a0}"
        );
        cx.executor().advance_clock(CLEAR_AFTER);
        cx.run_until_parked();
        cx.update(|app| assert_eq!(owner.read(app).voice.status.text, ""));
    }
}

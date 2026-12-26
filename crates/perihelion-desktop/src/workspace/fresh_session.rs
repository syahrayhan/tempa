//! `/clear`, as in T3 Code: it arms a fresh agent session, a card says so, and the next message
//! of the chat starts that session below a "New session" divider.

use super::*;

/// The divider above the first message of a fresh session.
pub(super) fn divider(cx: &App) -> AnyElement {
    let palette = theme::palette(cx);
    let line = || div().flex_1().h(px(1.)).bg(cx.theme().border);
    h_flex()
        .w_full()
        .py_1()
        .gap_2()
        .text_xs()
        .text_color(palette.text_secondary)
        .child(line())
        .child(Icon::new(IconName::Eraser).xsmall())
        .child("New session")
        .child(line())
        .into_any_element()
}

impl Workspace {
    /// Whether the next message of `thread` is to start a fresh session: `/clear` armed one and
    /// no waiting follow-up carries it already.
    pub(super) fn fresh_session_due(&self, thread: &ThreadId) -> bool {
        !self.queue.has_fresh(thread) && self.engine.fresh_session_armed(thread)
    }

    pub(super) fn arm_fresh_session(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        // A chat where nothing was said is fresh already.
        if let Err(error) = self.engine.arm_fresh_session(&thread) {
            self.fail("Couldn't start a fresh session", error);
        }
        cx.notify();
    }

    fn keep_session(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        if let Err(error) = self.engine.disarm_fresh_session(&thread) {
            self.fail("Couldn't keep the session", error);
        }
        cx.notify();
    }

    /// Ends the agent processes of `thread`: they remember what was said.
    pub(super) fn end_thread_agents(&mut self, thread: &ThreadId) {
        self.live.retain(|_, live| {
            let ends = live.thread_id == *thread;
            if ends {
                live.connection.shutdown();
            }
            !ends
        });
    }

    pub(super) fn render_fresh_session(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.fresh_session_due(&open.thread.id) {
            return None;
        }
        let palette = theme::palette(cx);
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_xs()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(palette.inset)
                .child(Icon::new(IconName::Eraser).xsmall())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child("Your next message starts a fresh session")
                        .child(
                            div()
                                .text_color(palette.text_secondary)
                                .child("The agent won't see earlier messages in this thread."),
                        ),
                )
                .child(
                    Button::new("fresh-session-keep")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Keep the current session")
                        .accessibility_label("Keep the current session")
                        .on_click(cx.listener(|this, _, _, cx| this.keep_session(cx))),
                )
                .into_any_element(),
        )
    }
}

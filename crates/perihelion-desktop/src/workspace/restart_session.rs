//! "Restart agent session": ends the open chat's agent processes, so the next message starts one
//! with the tools, skills and servers there are now. The conversation stays.

use super::*;

impl Workspace {
    pub(super) fn restart_agent_session(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        // The palette hides the command then; a turn may have started since it opened.
        if self.thread_busy(&thread) {
            return;
        }
        self.end_thread_agents(&thread);
        self.notice =
            Some("Your next message restarts the agent. This conversation is kept.".into());
        cx.notify();
    }
}

//! Runs "Delete old tool calls" chat by chat, off the UI thread.

use perihelion_core::now_ms;

use super::*;

impl Workspace {
    /// Does nothing unless a pass is due, see `Engine::start_tool_call_pruning`.
    pub(super) fn prune_old_tool_calls(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let starter = engine.clone();
            let started = cx
                .background_spawn(async move { starter.start_tool_call_pruning(now_ms()) })
                .await;
            let mut pass = match started {
                Ok(Some(pass)) => pass,
                Ok(None) => return,
                Err(error) => return log::warn!("deleting old tool calls: {error}"),
            };
            for chat in std::mem::take(&mut pass.chats) {
                // Asked each time: the user may have opened it since.
                let Ok(open) = this.read_with(cx, |this, _| this.on_screen(&chat.id)) else {
                    return;
                };
                if open {
                    continue;
                }
                let engine = engine.clone();
                let mut removed = pass.removed;
                let (result, removed) = cx
                    .background_spawn(async move {
                        let result = engine.prune_tool_calls(&chat, &mut removed, now_ms());
                        (result, removed)
                    })
                    .await;
                pass.removed = removed;
                match result {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        log::warn!("deleting old tool calls: {error}");
                        break;
                    }
                }
            }
            let finished = cx
                .background_spawn(async move { engine.finish_tool_call_pruning(pass, now_ms()) })
                .await;
            if let Err(error) = finished {
                log::warn!("deleting old tool calls: {error}");
            }
        })
        .detach();
    }
}

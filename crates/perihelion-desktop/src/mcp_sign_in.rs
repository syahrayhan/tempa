//! Signing a URL server in from the window: the settings page and a chat's
//! notice both do it this way.

use gpui_kit::{AppContext as _, Context};
use perihelion_engine::{Engine, McpServerConfig};

/// Opens the server's sign-in page in the system browser and waits for the
/// answer. Only ever called from a press on "Sign in".
pub(crate) fn sign_in<V: 'static>(
    engine: Engine,
    server: McpServerConfig,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Result<(), String>, &mut Context<V>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        let starter = engine.clone();
        let attempt = cx
            .background_spawn(async move { starter.start_mcp_sign_in(&server) })
            .await;
        let result = match attempt {
            Ok(attempt) => match cx.update(|cx| crate::links::open_url(&attempt.url, cx)) {
                Ok(()) => {
                    cx.background_spawn(async move { engine.finish_mcp_sign_in(attempt) })
                        .await
                }
                Err(why) => Err(why),
            },
            Err(why) => Err(why),
        };
        let _ = this.update(cx, |this, cx| {
            done(this, result, cx);
            cx.notify();
        });
    })
    .detach();
}

//! The background work the power profile gates: see
//! [`tempa_engine::Background`].

use super::*;
use tempa_engine::{Background, PowerProfile, host_power};

/// How soon a changed health interval takes hold.
const LOOK_EVERY: Duration = Duration::from_secs(15);

impl Workspace {
    /// The choices in effect, or `None` while Tempa is in the background and
    /// the profile waits for it to come forward.
    pub(super) fn background_work(&self, cx: &App) -> Option<Background> {
        (self.settings.power_profile == PowerProfile::Performance || cx.active_window().is_some())
            .then(|| Background::of(&self.settings))
    }

    /// Looks again for installed agent CLIs on the provider health interval.
    pub(super) fn start_provider_health(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                waited += LOOK_EVERY;
                let Ok(due) = this.update(cx, |this, cx| {
                    this.background_work(cx).filter(|background| {
                        let secs = u64::from(background.provider_health_secs);
                        secs > 0 && waited.as_secs() >= secs
                    })
                }) else {
                    break;
                };
                let Some(background) = due else { continue };
                let allowed = cx
                    .background_spawn(async move { background.allows(host_power()) })
                    .await;
                if !allowed {
                    continue;
                }
                waited = Duration::ZERO;
                let refreshed = this.update(cx, |this, cx| {
                    this.reload_agents();
                    cx.notify();
                });
                if refreshed.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

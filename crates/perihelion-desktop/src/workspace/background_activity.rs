//! The background work the power profile gates: see
//! [`perihelion_engine::Background`].

use super::*;
use perihelion_engine::{Background, PowerProfile};

/// How soon a changed health interval takes hold.
const LOOK_EVERY: Duration = Duration::from_secs(15);

/// The choices in effect, or `None` while Perihelion is in the background and
/// the profile waits for it to come forward.
pub(crate) fn background_work(settings: &AppSettings, cx: &App) -> Option<Background> {
    (settings.power_profile == PowerProfile::Performance || cx.active_window().is_some())
        .then(|| Background::of(settings))
}

impl Workspace {
    pub(super) fn background_work(&self, cx: &App) -> Option<Background> {
        background_work(&self.settings, cx)
    }

    /// Looks again for installed agent CLIs on the provider health interval.
    pub(super) fn start_provider_health(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                waited += LOOK_EVERY;
                let Ok(due) = this.update(cx, |this, cx| {
                    this.background_work(cx)
                        .filter(|background| {
                            let secs = u64::from(background.provider_health_secs);
                            secs > 0 && waited.as_secs() >= secs
                        })
                        .map(|background| (background, this.engine.clone(), this.host_power))
                }) else {
                    break;
                };
                let Some((background, engine, host_power)) = due else {
                    continue;
                };
                // Looking for programs on PATH stays off the UI thread.
                let agents = cx
                    .background_spawn(async move {
                        background
                            .allows(host_power())
                            .then(|| engine.workspace_agents())
                    })
                    .await;
                let Some(agents) = agents else { continue };
                waited = Duration::ZERO;
                let refreshed = this.update(cx, |this, cx| {
                    let mut shown = agents.clone();
                    this.turn_on_for_project(&mut shown);
                    if this.agents != shown {
                        this.set_agents(agents);
                        cx.notify();
                    }
                });
                if refreshed.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::Root;
    use gpui_kit::{TestAppContext, px, size};
    use perihelion_engine::HostPower;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "git {args:?}");
    }

    #[gpui_kit::test]
    fn background_work_keeps_limits_follows_the_interval_and_waits_while_paused(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let code = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let repo = code.path().join("demo");
        let project = engine.create_demo_project(&repo).unwrap();
        let remote = code.path().join("remote.git");
        git(
            code.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        let chat = engine
            .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings.set_power_profile(PowerProfile::BatterySaver);
        engine.save_settings(&settings).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let window = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            window.activate_window();
            owner.update(app, |owner, cx| {
                owner.host_power = HostPower::default;
                owner.open_thread(&chat.id, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        // Battery saver never fetches; Balanced does at once.
        let fetched = repo.join(".git/FETCH_HEAD");
        assert!(!fetched.exists());
        cx.update_window(window.into(), |_, _, app| {
            owner.update(app, |owner, cx| {
                let mut settings = owner.settings.clone();
                settings.set_power_profile(PowerProfile::Balanced);
                owner.apply_settings(settings, cx);
            });
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert!(fetched.exists(), "fetches at once");

        // While paused, the timer refreshes nothing.
        owner.update(cx, |owner, _| {
            owner.host_power = || HostPower {
                locked: true,
                ..HostPower::default()
            };
        });
        std::fs::write(repo.join("unseen.txt"), "new").unwrap();
        cx.executor().advance_clock(Duration::from_secs(31));
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let open = owner.open.as_ref().unwrap();
            assert!(!open.changes.iter().any(|c| c.path == "unseen.txt"));
        });

        // The health look keeps account limits, and brings the list up to date.
        let (revision, agents) = owner.update(cx, |owner, _| {
            owner.host_power = HostPower::default;
            let agents = owner.agents.clone();
            owner.agents.pop();
            (owner.quota_profile_revision, agents)
        });
        for _ in 0..24 {
            cx.executor().advance_clock(LOOK_EVERY);
            cx.run_until_parked();
        }
        owner.read_with(cx, |owner, _| {
            assert_eq!(owner.quota_profile_revision, revision);
            assert_eq!(owner.agents, agents);
        });
    }

    #[gpui_kit::test]
    fn a_failed_check_of_ci_no_longer_keeps_the_computer_awake(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let code = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine
            .create_demo_project(&code.path().join("demo"))
            .unwrap();
        let chat = engine
            .create_thread(&project.id, "Watched", Isolation::Worktree)
            .unwrap();
        engine.set_ci_autofix(&chat.id, true).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        owner.update(cx, |owner, _| {
            owner.ci_waiting.insert(chat.id.clone());
        });
        // Gone from the store, so the look at its checks fails.
        engine.store().delete_thread(&chat.id).unwrap();
        cx.executor().advance_clock(Duration::from_secs(121));
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| assert!(owner.ci_waiting.is_empty()));
    }
}

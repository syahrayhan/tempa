//! What is behind and what is being updated, shared by every window. The
//! checks and the commands run on the background executor; an update's process
//! group is killed when it is cancelled and when the app quits.

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use tempa_acp::{
    Cancel,
    app_release::{AppRelease, Unreachable, is_nightly},
    provider_release::{ReleaseCheck, UpdateCommand, UpdateFailure, Vendor},
};
use tempa_engine::{Engine, UpdateTrack};

/// The first look waits out the app's start; later ones follow this pace.
const FIRST_LOOK: Duration = Duration::from_secs(15);
const LOOK_EVERY: Duration = Duration::from_secs(30 * 60);
/// T3 Code's pace for its own app: hourly, and once more soon after a failure.
const APP_EVERY: Duration = Duration::from_secs(60 * 60);
const APP_RETRY: Duration = Duration::from_secs(2 * 60);
/// How long a good answer and a failed check are reused.
const TTL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY: Duration = Duration::from_secs(5 * 60);

/// The agent CLIs Tempa knows how to check, in the order they are updated.
pub(crate) const VENDORS: [Vendor; 3] = [Vendor::Codex, Vendor::Claude, Vendor::Antigravity];

pub(crate) fn provider_id(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Codex => "codex",
        Vendor::Claude => "claude-code",
        Vendor::Antigravity => "antigravity",
    }
}

pub(crate) fn provider_name(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Codex => "Codex",
        Vendor::Claude => "Claude Code",
        Vendor::Antigravity => "Antigravity",
    }
}

type Inspect = Arc<dyn Fn(Vendor) -> ReleaseCheck + Send + Sync>;
type Install = Arc<
    dyn Fn(&UpdateCommand, &Cancel, &dyn Fn(String)) -> Result<(), UpdateFailure> + Send + Sync,
>;

/// The releases of this build's own project, asked with its track.
type AskApp = Arc<dyn Fn(bool) -> Result<Option<AppRelease>, Unreachable> + Send + Sync>;

/// The track followed when the user chose none: the running build's own.
pub(crate) fn update_track(chosen: Option<UpdateTrack>) -> UpdateTrack {
    chosen.unwrap_or_else(|| {
        if env!("CARGO_PKG_VERSION")
            .parse()
            .is_ok_and(|version| is_nightly(&version))
        {
            UpdateTrack::Nightly
        } else {
            UpdateTrack::Stable
        }
    })
}

/// The programs and requests behind the checks; tests put fakes here.
#[derive(Clone)]
pub(crate) struct Tools {
    pub(crate) inspect: Inspect,
    pub(crate) install: Install,
    pub(crate) app: AskApp,
}

impl Default for Tools {
    /// No test runs a real CLI, sends a request or installs anything unless it
    /// puts its own fakes here.
    #[cfg(test)]
    fn default() -> Self {
        Self {
            inspect: Arc::new(|_| ReleaseCheck::default()),
            install: Arc::new(|_, _, _| panic!("a test installed without a fake")),
            app: Arc::new(|_| Err(Unreachable)),
        }
    }

    #[cfg(not(test))]
    fn default() -> Self {
        Self {
            inspect: Arc::new(tempa_acp::provider_release::check_installed),
            install: Arc::new(tempa_acp::provider_release::run_update),
            app: Arc::new(|nightly| {
                tempa_acp::app_release::check_app(
                    env!("CARGO_PKG_REPOSITORY"),
                    env!("CARGO_PKG_VERSION"),
                    nightly,
                )
            }),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Run {
    #[default]
    Idle,
    Queued,
    Running(String),
    Updated,
    Failed(UpdateFailure),
}

#[derive(Default)]
pub(crate) struct Agent {
    pub(crate) check: Option<(Instant, ReleaseCheck)>,
    checking: Option<Task<()>>,
    pub(crate) run: Run,
    cancel: Arc<Cancel>,
}

impl Agent {
    pub(crate) fn checking(&self) -> bool {
        self.checking.is_some()
    }
    pub(crate) fn busy(&self) -> bool {
        matches!(self.run, Run::Queued | Run::Running(_))
    }
    /// A newer release exists, or the last update did not take.
    pub(crate) fn behind(&self) -> bool {
        self.check.as_ref().is_some_and(|(_, c)| c.is_newer()) || matches!(self.run, Run::Failed(_))
    }
    /// Behind, and Tempa knows a command it may run.
    pub(crate) fn updatable(&self) -> bool {
        self.behind()
            && !self.busy()
            && self.check.as_ref().is_some_and(|(_, c)| c.update.is_some())
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn fresh(at: Instant, check: &ReleaseCheck, now: Instant) -> bool {
    let complete = check.release.is_some() && check.installed.is_some();
    now.saturating_duration_since(at) < if complete { TTL } else { RETRY }
}

/// What the version read after a command says about it. Only a version that
/// was read again and is not behind counts as updated.
fn verdict(result: Result<(), UpdateFailure>, after: &ReleaseCheck) -> Run {
    let failed = |message: &str| {
        Run::Failed(UpdateFailure {
            message: message.to_owned(),
            output: String::new(),
        })
    };
    match result {
        Err(failure) => Run::Failed(failure),
        Ok(()) if after.installed.is_none() || after.release.is_none() => {
            failed("Update command completed, but Tempa could not verify the version.")
        }
        Ok(()) if after.is_newer() => {
            failed("Update command completed, but Tempa still detects an outdated version.")
        }
        Ok(()) => Run::Updated,
    }
}

/// What is known of a newer Tempa.
#[derive(Default)]
pub(crate) struct AppState {
    pub(crate) release: Option<AppRelease>,
    /// When GitHub last answered, or was last asked in vain.
    asked: Option<Instant>,
    pub(crate) failed: bool,
    task: Option<Task<()>>,
}

impl AppState {
    pub(crate) fn checking(&self) -> bool {
        self.task.is_some()
    }
    pub(crate) fn answered(&self) -> bool {
        self.asked.is_some() && !self.failed
    }
}

pub(crate) struct Updates {
    engine: Engine,
    pub(crate) tools: Tools,
    agents: HashMap<Vendor, Agent>,
    /// Waiting updates, and whether each was started by itself.
    queue: VecDeque<(Vendor, bool)>,
    worker: Option<Task<()>>,
    watcher: Option<Task<()>>,
    pub(crate) app: AppState,
}

struct Shared(Entity<Updates>);
impl Global for Shared {}

/// The app's one record of updates.
pub(crate) fn shared(engine: &Engine, cx: &mut App) -> Entity<Updates> {
    if let Some(shared) = cx.try_global::<Shared>() {
        return shared.0.clone();
    }
    let engine = engine.clone();
    let updates = cx.new(|cx: &mut Context<Updates>| {
        cx.on_app_quit(|this, _| {
            this.cancel_all();
            std::future::ready(())
        })
        .detach();
        Updates {
            engine,
            tools: Tools::default(),
            agents: HashMap::new(),
            queue: VecDeque::new(),
            worker: None,
            watcher: None,
            app: AppState::default(),
        }
    });
    cx.set_global(Shared(updates.clone()));
    updates
}

/// Starts looking for updates; the app calls this once, after its start.
pub fn watch(engine: &Engine, cx: &mut App) {
    shared(engine, cx).update(cx, |updates, cx| updates.watch(cx));
}

impl Updates {
    /// A custom agent or an overridden program is never checked or updated.
    pub(crate) fn eligible(engine: &Engine, vendor: Vendor) -> bool {
        engine.settings().is_ok_and(|settings| {
            !settings.provider_overrides.iter().any(|o| {
                o.provider_id == provider_id(vendor)
                    && o.binary_path
                        .as_deref()
                        .is_some_and(|p| !p.trim().is_empty())
            })
        })
    }

    pub(crate) fn agent(&self, vendor: Vendor) -> Option<&Agent> {
        self.agents.get(&vendor)
    }

    /// What the last checks found.
    pub(crate) fn checks(&self) -> HashMap<Vendor, ReleaseCheck> {
        self.agents
            .iter()
            .filter_map(|(v, a)| Some((*v, a.check.as_ref()?.1.clone())))
            .collect()
    }

    /// Agents that are behind, updating or failed, in a fixed order.
    pub(crate) fn pending(&self) -> Vec<(Vendor, &Agent)> {
        VENDORS
            .into_iter()
            .filter_map(|v| Some((v, self.agents.get(&v)?)))
            .filter(|(v, a)| (a.behind() || a.busy()) && Self::eligible(&self.engine, *v))
            .collect()
    }

    /// Asks again what is installed and released. A recent answer is kept,
    /// unless the user asked (`manual`).
    pub(crate) fn check(&mut self, vendor: Vendor, manual: bool, cx: &mut Context<Self>) {
        if !Self::eligible(&self.engine, vendor) {
            return;
        }
        let agent = self.agents.entry(vendor).or_default();
        if agent.checking.is_some() || agent.busy() {
            return;
        }
        if !manual
            && agent
                .check
                .as_ref()
                .is_some_and(|(at, check)| fresh(*at, check, Instant::now()))
        {
            return;
        }
        let inspect = self.tools.inspect.clone();
        agent.checking = Some(cx.spawn(async move |this, cx| {
            let check = cx.background_spawn(async move { inspect(vendor) }).await;
            let _ = this.update(cx, |this, cx| {
                let agent = this.agents.entry(vendor).or_default();
                agent.checking = None;
                // Updated outside Tempa since the failure.
                if check.installed.is_some() && check.release.is_some() && !check.is_newer() {
                    agent.run = Run::Idle;
                }
                agent.check = Some((Instant::now(), check));
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Queues the update of one agent that is behind. Updates run one at a
    /// time: two installers of one kind must not write together.
    pub(crate) fn update(&mut self, vendor: Vendor, auto: bool, cx: &mut Context<Self>) {
        if !Self::eligible(&self.engine, vendor) {
            return;
        }
        let Some(agent) = self.agents.get_mut(&vendor).filter(|a| a.updatable()) else {
            return;
        };
        agent.run = Run::Queued;
        agent.checking = None;
        agent.cancel = Arc::default();
        self.queue.push_back((vendor, auto));
        if self.worker.is_none() {
            self.worker = Some(self.work(cx));
        }
        cx.notify();
    }

    /// Asks whether a newer Tempa was published, unless the check is off.
    pub(crate) fn check_app(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Ok(settings) = self.engine.settings() else {
            return;
        };
        let recent = self
            .app
            .asked
            .is_some_and(|at| at.elapsed() < APP_EVERY - Duration::from_secs(60));
        if !settings.check_app_updates || self.app.checking() || (!manual && recent) {
            return;
        }
        let nightly = update_track(settings.update_track) == UpdateTrack::Nightly;
        let ask = self.tools.app.clone();
        self.app.task = Some(cx.spawn(async move |this, cx| {
            let mut answer = cx
                .background_spawn({
                    let ask = ask.clone();
                    async move { ask(nightly) }
                })
                .await;
            if answer.is_err() {
                cx.background_executor().timer(APP_RETRY).await;
                let still_on = this.update(cx, |this, _| {
                    this.engine.settings().is_ok_and(|s| s.check_app_updates)
                });
                if still_on.unwrap_or(false) {
                    answer = cx.background_spawn(async move { ask(nightly) }).await;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.app.task = None;
                this.app.asked = Some(Instant::now());
                this.app.failed = answer.is_err();
                if let Ok(release) = answer {
                    this.app.release = release;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Forgets the answer of another track, or of a check now turned off.
    pub(crate) fn reset_app(&mut self, cx: &mut Context<Self>) {
        self.app = AppState::default();
        self.check_app(true, cx);
        cx.notify();
    }

    /// Looks for updates by itself for as long as the app runs. Only the app
    /// starts this, so tests run no program and send no request of their own.
    pub(crate) fn watch(&mut self, cx: &mut Context<Self>) {
        self.watcher = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_LOOK).await;
            while this.update(cx, |this, cx| this.look(cx)).is_ok() {
                cx.background_executor().timer(LOOK_EVERY).await;
            }
        }));
    }

    /// Updates by itself what the last look found, then looks again where the
    /// settings allow. T3 Code paces its own sweep the same way.
    pub(crate) fn look(&mut self, cx: &mut Context<Self>) {
        self.update_by_itself(now_ms(), cx);
        self.check_app(false, cx);
        if self
            .engine
            .settings()
            .is_ok_and(|s| s.check_provider_releases)
        {
            for vendor in VENDORS {
                self.check(vendor, false, cx);
            }
        }
    }

    fn may_update_by_itself(&self) -> bool {
        self.engine
            .settings()
            .is_ok_and(|s| s.auto_update_providers && s.check_provider_releases)
            && !self.engine.agents_busy()
    }

    pub(crate) fn update_by_itself(&mut self, now_ms: i64, cx: &mut Context<Self>) {
        if !self.may_update_by_itself() {
            return;
        }
        for vendor in VENDORS {
            let release = self
                .agents
                .get(&vendor)
                .filter(|a| a.updatable())
                .and_then(|a| a.check.as_ref())
                .filter(|(_, c)| c.is_newer())
                .and_then(|(_, c)| c.release.clone());
            if let Some(release) = release
                && self
                    .engine
                    .auto_update_due(provider_id(vendor), &release.to_string(), now_ms)
            {
                self.update(vendor, true, cx);
            }
        }
    }

    pub(crate) fn update_all(&mut self, cx: &mut Context<Self>) {
        for vendor in VENDORS {
            self.update(vendor, false, cx);
        }
    }

    pub(crate) fn cancel(&mut self, vendor: Vendor, cx: &mut Context<Self>) {
        let Some(agent) = self.agents.get_mut(&vendor) else {
            return;
        };
        agent.cancel.cancel();
        if agent.run == Run::Queued {
            agent.run = Run::Idle;
            // Called off by the user: it must not queue itself again at once.
            if self.queue.contains(&(vendor, true)) {
                self.engine
                    .auto_update_attempted(provider_id(vendor), now_ms());
            }
            self.queue.retain(|(v, _)| *v != vendor);
        }
        cx.notify();
    }

    fn cancel_all(&mut self) {
        self.queue.clear();
        for agent in self.agents.values() {
            agent.cancel.cancel();
        }
    }

    fn work(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, _| {
                    while let Some((vendor, auto)) = this.queue.pop_front() {
                        // While this one waited an agent may have started work,
                        // or its program been overridden. An automatic run
                        // counts as it starts, so that a cancelled one waits a
                        // day too, and one that cannot be counted never runs.
                        let dropped = !Self::eligible(&this.engine, vendor)
                            || (auto
                                && !(this.may_update_by_itself()
                                    && this
                                        .engine
                                        .auto_update_attempted(provider_id(vendor), now_ms())));
                        let Some(agent) = this.agents.get_mut(&vendor) else {
                            continue;
                        };
                        if dropped {
                            agent.run = Run::Idle;
                            continue;
                        }
                        return Some((vendor, agent.cancel.clone()));
                    }
                    this.worker = None;
                    None
                });
                let Ok(Some((vendor, cancel))) = next else {
                    break;
                };
                let Ok(tools) = this.update(cx, |this, cx| {
                    this.set_run(vendor, Run::Running(String::new()), cx);
                    this.tools.clone()
                }) else {
                    break;
                };
                // The command comes from a look taken now: the CLI may have
                // been reinstalled or updated elsewhere since the last one.
                let inspect = tools.inspect.clone();
                let before = cx.background_spawn(async move { inspect(vendor) }).await;
                let current =
                    before.installed.is_some() && before.release.is_some() && !before.is_newer();
                let Some(command) = before.update.clone().filter(|_| !current) else {
                    let _ = this.update(cx, |this, cx| {
                        let agent = this.agents.entry(vendor).or_default();
                        agent.run = if current { Run::Updated } else { Run::Idle };
                        agent.check = Some((Instant::now(), before));
                        cx.notify();
                    });
                    continue;
                };
                let (lines, progress) = async_channel::unbounded();
                let (install, stop) = (tools.install.clone(), cancel.clone());
                let running = cx.background_spawn(async move {
                    install(&command, &stop, &|line| {
                        let _ = lines.try_send(line);
                    })
                });
                while let Ok(line) = progress.recv().await {
                    let _ = this.update(cx, |this, cx| {
                        this.set_run(vendor, Run::Running(line), cx);
                    });
                }
                let result = running.await;
                let inspect = tools.inspect.clone();
                let after = cx.background_spawn(async move { inspect(vendor) }).await;
                let finished = this.update(cx, |this, cx| {
                    this.finish(vendor, result, after, cancel.cancelled(), cx);
                });
                if finished.is_err() {
                    break;
                }
            }
        })
    }

    fn set_run(&mut self, vendor: Vendor, run: Run, cx: &mut Context<Self>) {
        self.agents.entry(vendor).or_default().run = run;
        cx.notify();
    }

    fn finish(
        &mut self,
        vendor: Vendor,
        result: Result<(), UpdateFailure>,
        mut after: ReleaseCheck,
        cancelled: bool,
        cx: &mut Context<Self>,
    ) {
        let agent = self.agents.entry(vendor).or_default();
        // A release that cannot be fetched now was known a moment ago.
        if after.release.is_none() {
            after.release = agent.check.as_ref().and_then(|(_, c)| c.release.clone());
        }
        // A cancelled command leaves the agent behind, unless it had finished
        // the install already; that is for the version to say.
        agent.run = if cancelled && after.installed.is_some() {
            Run::Idle
        } else {
            verdict(result, &after)
        };
        agent.check = Some((Instant::now(), after));
        cx.notify();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use std::sync::{Mutex, atomic::AtomicBool, atomic::Ordering};

    pub(crate) fn release(installed: &str, release: &str) -> ReleaseCheck {
        ReleaseCheck {
            latest_channel: false,
            installed: installed.parse().ok(),
            release: release.parse().ok(),
            command: Some("brew upgrade --cask codex".into()),
            update: Some(UpdateCommand {
                program: "/fake/brew".into(),
                args: vec!["upgrade".into()],
                env: vec![],
            }),
        }
    }

    /// Fake tools: the installed version moves only when `works` is set.
    pub(crate) fn fake(works: Arc<AtomicBool>, ran: Arc<Mutex<Vec<Vec<String>>>>) -> Tools {
        let done = Arc::new(AtomicBool::new(false));
        let installed = done.clone();
        Tools {
            app: Arc::new(|_| Err(Unreachable)),
            inspect: Arc::new(move |_| {
                let now = if installed.load(Ordering::SeqCst) {
                    "2.0.0"
                } else {
                    "1.0.0"
                };
                release(now, "2.0.0")
            }),
            install: Arc::new(move |command, _, progress| {
                ran.lock().expect("ran").push(command.args.clone());
                progress("Downloading".into());
                if works.load(Ordering::SeqCst) {
                    done.store(true, Ordering::SeqCst);
                    Ok(())
                } else {
                    Err(UpdateFailure {
                        message: "The update command failed.".into(),
                        output: "EACCES".into(),
                    })
                }
            }),
        }
    }

    #[gpui_kit::test]
    fn a_failed_update_stays_behind_until_a_retry_takes(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        let works = Arc::new(AtomicBool::new(false));
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let tools = fake(works.clone(), ran.clone());
        updates.update(cx, |this, cx| {
            this.tools = tools;
            // Nothing is updated before a check says it is behind.
            this.update_all(cx);
            this.check(Vendor::Codex, false, cx);
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty());
        updates.update(cx, |this, cx| this.update_all(cx));
        cx.run_until_parked();
        updates.read_with(cx, |this, _| {
            let agent = this.agent(Vendor::Codex).expect("codex");
            assert!(matches!(&agent.run, Run::Failed(f) if f.output == "EACCES"));
            assert!(agent.behind() && agent.updatable());
        });
        works.store(true, Ordering::SeqCst);
        updates.update(cx, |this, cx| this.update(Vendor::Codex, false, cx));
        cx.run_until_parked();
        updates.read_with(cx, |this, _| {
            assert_eq!(this.agent(Vendor::Codex).expect("codex").run, Run::Updated);
            assert!(this.pending().is_empty());
        });
        assert_eq!(ran.lock().expect("ran").len(), 2);
    }

    #[gpui_kit::test]
    fn a_queued_update_can_be_cancelled_and_an_override_is_never_updated(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let tools = fake(Arc::new(AtomicBool::new(true)), ran.clone());
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            this.update(Vendor::Codex, false, cx);
            this.cancel(Vendor::Codex, cx);
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty());
        let mut settings = engine.settings().expect("settings");
        settings.provider_overrides = vec![tempa_engine::ProviderOverride {
            provider_id: "codex".into(),
            binary_path: Some("/own/codex".into()),
            extra_args: vec![],
        }];
        engine.save_settings(&settings).expect("save");
        updates.update(cx, |this, cx| {
            this.update(Vendor::Codex, false, cx);
            assert!(this.pending().is_empty());
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty());
    }

    #[gpui_kit::test]
    fn an_automatic_update_needs_the_setting_and_a_day_old_release(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let tools = fake(Arc::new(AtomicBool::new(true)), ran.clone());
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        let day = 86_400_000;
        updates.update(cx, |this, cx| {
            this.update_by_itself(0, cx);
            this.update_by_itself(2 * day, cx);
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "off by default");
        engine
            .update_settings(|s| s.auto_update_providers = true)
            .expect("save");
        updates.update(cx, |this, cx| this.update_by_itself(0, cx));
        updates.update(cx, |this, cx| this.update_by_itself(day - 1, cx));
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "too young");
        updates.update(cx, |this, cx| {
            this.update_by_itself(day, cx);
            this.cancel(Vendor::Codex, cx);
        });
        cx.run_until_parked();
        assert!(
            ran.lock().expect("ran").is_empty(),
            "cancelled while queued"
        );
        updates.update(cx, |this, cx| this.update_by_itself(day, cx));
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "not again at once");
        // Counted by the real clock, so a day from now is past it.
        let later = now_ms() + day + 1;
        updates.update(cx, |this, cx| this.update_by_itself(later, cx));
        cx.run_until_parked();
        assert_eq!(ran.lock().expect("ran").len(), 1);
    }

    #[gpui_kit::test]
    fn an_agent_updated_elsewhere_is_not_installed_over(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let tools = fake(Arc::default(), ran.clone());
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            this.tools.inspect = Arc::new(|_| release("2.0.0", "2.0.0"));
            this.update(Vendor::Codex, false, cx);
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty());
        updates.read_with(cx, |this, _| assert!(this.pending().is_empty()));
    }

    #[gpui_kit::test]
    fn the_app_check_asks_nothing_while_off(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        engine
            .update_settings(|s| {
                s.check_app_updates = false;
                s.check_provider_releases = false;
            })
            .expect("save");
        let asked = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let mut tools = fake(Arc::default(), Arc::default());
        tools.app = Arc::new({
            let asked = asked.clone();
            move |nightly| {
                asked.lock().expect("asked").push(nightly);
                Ok(Some(AppRelease {
                    version: "9.0.0".parse().map_err(|_| Unreachable)?,
                    url: "https://github.com/o/r/releases/tag/v9.0.0".into(),
                }))
            }
        });
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.look(cx);
            this.reset_app(cx);
        });
        cx.run_until_parked();
        assert!(asked.lock().expect("asked").is_empty());
        engine
            .update_settings(|s| s.check_app_updates = true)
            .expect("save");
        updates.update(cx, |this, cx| this.look(cx));
        cx.run_until_parked();
        // A recent answer is kept.
        updates.update(cx, |this, cx| this.look(cx));
        cx.run_until_parked();
        assert_eq!(*asked.lock().expect("asked"), [false]);
        updates.read_with(cx, |this, _| assert!(this.app.release.is_some()));
    }

    #[test]
    fn only_a_version_read_again_counts_as_updated() {
        let failed = |run| matches!(run, Run::Failed(_));
        assert!(failed(verdict(Ok(()), &release("1.0.0", "2.0.0"))));
        assert!(failed(verdict(Ok(()), &release("?", "2.0.0"))));
        assert_eq!(verdict(Ok(()), &release("2.0.0", "2.0.0")), Run::Updated);
        let at = Instant::now();
        assert!(fresh(at, &release("1.0.0", "2.0.0"), at + RETRY));
        assert!(!fresh(at, &ReleaseCheck::default(), at + RETRY));
    }
}

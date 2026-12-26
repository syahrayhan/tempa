//! What is behind and what is being updated, shared by every window. The
//! checks and the commands run on the background executor; an update's process
//! group is killed when it is cancelled and when the app quits.

use crate::workspace::background_work;
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};
use perihelion_acp::{
    Cancel,
    app_release::{AppRelease, Unreachable, is_nightly},
    provider_release::{ReleaseCheck, UpdateCommand, UpdateFailure, Vendor},
};
use perihelion_engine::{AppSettings, Engine, HostPower, ProviderAccount, UpdateTrack};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

/// The first look waits out the app's start; later ones follow this pace.
const FIRST_LOOK: Duration = Duration::from_secs(15);
const LOOK_EVERY: Duration = Duration::from_secs(30 * 60);
/// How soon a look the background profile paused is tried again.
const LOOK_RETRY: Duration = Duration::from_secs(60);
/// T3 Code's pace for its own app: hourly, and once more soon after a failure.
const APP_EVERY: Duration = Duration::from_secs(60 * 60);
const APP_RETRY: Duration = Duration::from_secs(2 * 60);
/// How long a good answer and a failed check are reused.
const TTL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY: Duration = Duration::from_secs(5 * 60);

/// The agent CLIs Perihelion knows how to check, in the order they are updated.
pub(crate) const VENDORS: [Vendor; 4] = [
    Vendor::Codex,
    Vendor::Claude,
    Vendor::Antigravity,
    Vendor::Muse,
];

pub(crate) fn provider_id(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Codex => "codex",
        Vendor::Claude => "claude-code",
        Vendor::Antigravity => "antigravity",
        Vendor::Muse => "muse",
    }
}

pub(crate) fn provider_name(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Codex => "Codex",
        Vendor::Claude => "Claude Code",
        Vendor::Antigravity => "Antigravity",
        Vendor::Muse => "Muse Code",
    }
}

type Inspect = Arc<dyn Fn(Vendor) -> ReleaseCheck + Send + Sync>;
/// Whether it may wait for another copy of Perihelion comes after the command.
type Install = Arc<
    dyn Fn(&UpdateCommand, bool, &Cancel, &dyn Fn(String)) -> Result<(), UpdateFailure>
        + Send
        + Sync,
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
    pub(crate) power: fn() -> HostPower,
}

impl Default for Tools {
    /// No test runs a real CLI, sends a request or installs anything unless it
    /// puts its own fakes here.
    #[cfg(test)]
    fn default() -> Self {
        Self {
            inspect: Arc::new(|_| ReleaseCheck::default()),
            install: Arc::new(|_, _, _, _| panic!("a test installed without a fake")),
            app: Arc::new(|_| Err(Unreachable)),
            power: HostPower::default,
        }
    }

    #[cfg(not(test))]
    fn default() -> Self {
        Self {
            inspect: Arc::new(perihelion_acp::provider_release::check_installed),
            install: Arc::new(perihelion_acp::provider_release::run_update),
            app: Arc::new(|nightly| {
                perihelion_acp::app_release::check_app(
                    env!("CARGO_PKG_REPOSITORY"),
                    env!("CARGO_PKG_VERSION"),
                    nightly,
                )
            }),
            power: perihelion_engine::host_power,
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
    /// Behind, and Perihelion knows a command it may run.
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
            failed("Update command completed, but Perihelion could not verify the version.")
        }
        Ok(()) if after.is_newer() => {
            failed("Update command completed, but Perihelion still detects an outdated version.")
        }
        Ok(()) => Run::Updated,
    }
}

/// What a look found, over what was known before it: a release that could not
/// be fetched stays known, and a CLI that is gone keeps its command.
fn merged(old: Option<&ReleaseCheck>, mut new: ReleaseCheck) -> ReleaseCheck {
    let Some(old) = old else {
        return new;
    };
    // Both or neither: a CLI that moved to another installer is not updated with
    // the old one's command.
    if new.installed.is_none() && new.command.is_none() {
        new.command = old.command.clone();
        new.update = old.update.clone();
    }
    new.release = new.release.or_else(|| old.release.clone());
    new
}

/// A program the user chose is never checked or updated.
fn overridden(settings: &AppSettings, vendor: Vendor) -> bool {
    settings.provider_overrides.iter().any(|o| {
        o.provider_id == provider_id(vendor)
            && o.binary_path
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
    })
}

/// Whether nothing uses this CLI: every instance its provider has is off.
/// `accounts` may hold those of other providers too.
pub(crate) fn unused(settings: &AppSettings, vendor: Vendor, accounts: &[ProviderAccount]) -> bool {
    let id = provider_id(vendor);
    let own: Vec<_> = accounts
        .iter()
        .filter(|a| a.provider_id == id)
        .cloned()
        .collect();
    perihelion_engine::instances(id, &own).all(|account| {
        let account = account.map(|a| a.id.as_str());
        settings.is_off(&perihelion_core::provider_scope(id, account))
    })
}

/// Whether one window runs an agent right now.
type AtWork = Box<dyn Fn(&App) -> bool>;

/// What is known of a newer Perihelion.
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
    /// Waiting updates; one started by itself names the release that waited.
    queue: VecDeque<(Vendor, Option<String>)>,
    at_work: Vec<AtWork>,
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
            at_work: Vec::new(),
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
    fn eligible(&self, vendor: Vendor) -> bool {
        let accounts = self.engine.provider_accounts(provider_id(vendor));
        self.engine.settings().is_ok_and(|settings| {
            !overridden(&settings, vendor)
                && !accounts.is_ok_and(|accounts| unused(&settings, vendor, &accounts))
        })
    }

    /// Asked before an update starts by itself; a window adds what it runs.
    pub(crate) fn add_work(&mut self, at_work: impl Fn(&App) -> bool + 'static) {
        self.at_work.push(Box::new(at_work));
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
    pub(crate) fn pending(
        &self,
        settings: &AppSettings,
        accounts: &[ProviderAccount],
    ) -> Vec<(Vendor, &Agent)> {
        VENDORS
            .into_iter()
            .filter_map(|v| Some((v, self.agents.get(&v)?)))
            .filter(|(v, a)| (a.behind() || a.busy()) && !overridden(settings, *v))
            .filter(|(v, a)| a.busy() || !unused(settings, *v, accounts))
            .collect()
    }

    /// Asks again what is installed and released. A recent answer is kept,
    /// unless the user asked (`manual`).
    pub(crate) fn check(&mut self, vendor: Vendor, manual: bool, cx: &mut Context<Self>) {
        if !self.eligible(vendor) {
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
                let fetched = check.release.is_some();
                let check = merged(agent.check.as_ref().map(|(_, c)| c), check);
                // Updated outside Perihelion since the failure.
                if check.installed.is_some() && check.release.is_some() && !check.is_newer() {
                    agent.run = Run::Idle;
                }
                // A release that could not be fetched is asked for again soon.
                let now = Instant::now();
                let at = if fetched || check.release.is_none() {
                    now
                } else {
                    now.checked_sub(TTL - RETRY).unwrap_or(now)
                };
                agent.check = Some((at, check));
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Queues the update of one agent that is behind. Updates run one at a
    /// time: two installers of one kind must not write together.
    pub(crate) fn update(&mut self, vendor: Vendor, auto: bool, cx: &mut Context<Self>) {
        if !self.eligible(vendor) {
            return;
        }
        let Some(agent) = self.agents.get_mut(&vendor).filter(|a| a.updatable()) else {
            return;
        };
        let due = agent
            .check
            .as_ref()
            .filter(|_| auto)
            .and_then(|(_, c)| Some(c.release.as_ref()?.to_string()));
        agent.run = Run::Queued;
        agent.checking = None;
        agent.cancel = Arc::default();
        self.queue.push_back((vendor, due));
        if self.worker.is_none() {
            self.worker = Some(self.work(cx));
        }
        cx.notify();
    }

    /// Asks whether a newer Perihelion was published, unless the check is off.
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
            while let Ok(look) = this.update(cx, |this, cx| this.look(cx)) {
                let wait = if look.await { LOOK_EVERY } else { LOOK_RETRY };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    /// Whether the background activity profile lets work nobody asked for run.
    fn background_allows(&self, cx: &mut Context<Self>) -> Task<bool> {
        let background = self
            .engine
            .settings()
            .ok()
            .and_then(|settings| background_work(&settings, cx));
        let power = self.tools.power;
        cx.background_spawn(async move { background.is_some_and(|b| b.allows(power())) })
    }

    /// One [`Self::sweep`], unless the background profile pauses it (`false`).
    pub(crate) fn look(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        let allowed = self.background_allows(cx);
        cx.spawn(async move |this, cx| {
            allowed.await && this.update(cx, |this, cx| this.sweep(cx)).is_ok()
        })
    }

    /// Updates by itself what the last look found, then looks again where the
    /// settings allow. T3 Code paces its own sweep the same way.
    fn sweep(&mut self, cx: &mut Context<Self>) {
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

    fn may_update_by_itself(&self, cx: &App) -> bool {
        self.engine
            .settings()
            .is_ok_and(|s| s.auto_update_providers && s.check_provider_releases)
            && !self.engine.agents_busy()
            && !self.at_work.iter().any(|at_work| at_work(cx))
    }

    pub(crate) fn update_by_itself(&mut self, now_ms: i64, cx: &mut Context<Self>) {
        if !self.may_update_by_itself(cx) {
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
            if self
                .queue
                .iter()
                .any(|(v, due)| *v == vendor && due.is_some())
            {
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
            agent.cancel.cancel_now();
        }
    }

    fn work(&self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, _| {
                    while let Some((vendor, due)) = this.queue.pop_front() {
                        if let Some(agent) = this.agents.get(&vendor) {
                            return Some((vendor, due, agent.cancel.clone()));
                        }
                    }
                    this.worker = None;
                    None
                });
                let Ok(Some((vendor, due, cancel))) = next else {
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
                let (inspect, by_itself) = (tools.inspect.clone(), due.is_some());
                let (found, installing) = cx
                    .background_spawn(async move {
                        let found = inspect(vendor);
                        // One that started by itself does not wait for another
                        // copy of Perihelion: an agent may work by the time it is done.
                        let installing = by_itself
                            && found.update.as_ref().is_some_and(|update| {
                                perihelion_acp::provider_release::installer_busy(&update.program)
                            });
                        (found, installing)
                    })
                    .await;
                let paused = match due {
                    Some(_) if installing => true,
                    Some(_) => {
                        let Ok(allowed) = this.update(cx, |this, cx| this.background_allows(cx))
                        else {
                            break;
                        };
                        !allowed.await
                    }
                    None => false,
                };
                let Ok(command) = this.update(cx, |this, cx| {
                    let called_off = cancel.cancelled();
                    this.command_to_run(vendor, due.as_deref(), found, called_off, paused, cx)
                }) else {
                    break;
                };
                let Some(command) = command else {
                    continue;
                };
                let (lines, progress) = async_channel::unbounded();
                let (install, stop) = (tools.install.clone(), cancel.clone());
                let running = cx.background_spawn(async move {
                    install(&command, !by_itself, &stop, &|line| {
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

    /// The command to run after the fresh look `found`, or `None` with the
    /// reason recorded. The look took a while, so everything that allowed the
    /// update is asked again, and an automatic one counts only from here.
    fn command_to_run(
        &mut self,
        vendor: Vendor,
        due: Option<&str>,
        found: ReleaseCheck,
        called_off: bool,
        paused: bool,
        cx: &mut Context<Self>,
    ) -> Option<UpdateCommand> {
        let current = found.installed.is_some() && found.release.is_some() && !found.is_newer();
        // The release that waited its day, on a CLI that is still there.
        let waited = due.is_none_or(|due| {
            found.installed.is_some()
                && found.release.as_ref().is_some_and(|r| r.to_string() == due)
        });
        let known = self.agents.get(&vendor)?.check.as_ref().map(|(_, c)| c);
        // Only the retry of a CLI an update removed runs the last known command.
        let removed = known.filter(|c| c.installed.is_none() && found.command.is_none());
        let update = found
            .update
            .clone()
            .or_else(|| removed.and_then(|c| c.update.clone()));
        let check = merged(known, found);
        let allowed =
            self.eligible(vendor) && (due.is_none() || (!paused && self.may_update_by_itself(cx)));
        let count = |this: &Self| {
            this.engine
                .auto_update_attempted(provider_id(vendor), now_ms())
        };
        let (run, command) = if current {
            (Run::Updated, None)
        } else if called_off {
            // Called off by the user: it must not queue itself again at once.
            if due.is_some() {
                count(self);
            }
            (Run::Idle, None)
        } else if !waited || !allowed {
            (Run::Idle, None)
        } else if let Some(update) = update {
            if due.is_some() && !count(self) {
                (Run::Idle, None)
            } else {
                (Run::Running(String::new()), Some(update))
            }
        } else {
            let changed = UpdateFailure {
                message: "Provider installation changed. Refresh and try again.".into(),
                output: String::new(),
            };
            (Run::Failed(changed), None)
        };
        let agent = self.agents.entry(vendor).or_default();
        agent.check = Some((Instant::now(), check));
        agent.run = run;
        cx.notify();
        command
    }

    fn set_run(&mut self, vendor: Vendor, run: Run, cx: &mut Context<Self>) {
        self.agents.entry(vendor).or_default().run = run;
        cx.notify();
    }

    fn finish(
        &mut self,
        vendor: Vendor,
        result: Result<(), UpdateFailure>,
        after: ReleaseCheck,
        cancelled: bool,
        cx: &mut Context<Self>,
    ) {
        let agent = self.agents.entry(vendor).or_default();
        let after = merged(agent.check.as_ref().map(|(_, c)| c), after);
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
    use perihelion_engine::PowerProfile;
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
            power: HostPower::default,
            app: Arc::new(|_| Err(Unreachable)),
            inspect: Arc::new(move |_| {
                let now = if installed.load(Ordering::SeqCst) {
                    "2.0.0"
                } else {
                    "1.0.0"
                };
                release(now, "2.0.0")
            }),
            install: Arc::new(move |command, _, _, progress| {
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
            assert!(
                this.pending(&this.engine.settings().expect("settings"), &[])
                    .is_empty()
            );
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
        settings.provider_overrides = vec![perihelion_engine::ProviderOverride {
            provider_id: "codex".into(),
            binary_path: Some("/own/codex".into()),
            extra_args: vec![],
        }];
        engine.save_settings(&settings).expect("save");
        updates.update(cx, |this, cx| {
            this.update(Vendor::Codex, false, cx);
            assert!(
                this.pending(&this.engine.settings().expect("settings"), &[])
                    .is_empty()
            );
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty());
        // Nor one whose provider is off, until an account of it is in use.
        settings.provider_overrides.clear();
        engine.save_settings(&settings).expect("save");
        let pending = |cx: &mut TestAppContext| {
            updates.read_with(cx, |this, _| {
                let settings = this.engine.settings().expect("settings");
                let accounts = this.engine.provider_accounts("codex").expect("accounts");
                this.pending(&settings, &accounts).len()
            })
        };
        assert_eq!(pending(cx), 1);
        engine.set_instance_enabled("codex", false).expect("off");
        assert_eq!(pending(cx), 0);
        engine
            .add_provider_account("codex", "Work")
            .expect("account");
        assert_eq!(pending(cx), 1);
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
            .update_settings(|s| {
                s.auto_update_providers = true;
                s.set_power_profile(PowerProfile::Performance);
            })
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
    fn an_automatic_update_leaves_an_installer_another_copy_uses(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let mut tools = fake(Arc::new(AtomicBool::new(true)), ran.clone());
        // A name of its own, so that no real installer's lock is touched.
        let name = format!("fake-automatic-{}", std::process::id());
        let (inspect, program) = (tools.inspect.clone(), name.clone());
        tools.inspect = Arc::new(move |vendor| {
            let mut check = inspect(vendor);
            check.update.as_mut().expect("update").program = program.clone().into();
            check
        });
        engine
            .update_settings(|s| {
                s.auto_update_providers = true;
                s.set_power_profile(PowerProfile::Performance);
            })
            .expect("save");
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        let path = std::env::temp_dir().join(format!("tempa-update-{name}.lock"));
        let other = std::fs::File::create(&path).expect("lock file");
        other.lock().expect("the other copy holds it");
        let day = 86_400_000;
        updates.update(cx, |this, cx| {
            this.update_by_itself(0, cx);
            this.update_by_itself(day, cx);
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "two at once");
        updates.read_with(cx, |this, _| {
            assert_eq!(this.agent(Vendor::Codex).expect("codex").run, Run::Idle);
        });
        // It used no attempt, so it runs as soon as the other one is done.
        other.unlock().expect("unlock");
        updates.update(cx, |this, cx| this.update_by_itself(day, cx));
        cx.run_until_parked();
        assert_eq!(ran.lock().expect("ran").len(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_cli_that_moved_is_not_updated_with_the_old_command() {
        let old = release("1.0.0", "2.0.0");
        let gone = ReleaseCheck::default();
        assert_eq!(merged(Some(&old), gone.clone()).update, old.update);
        let moved = ReleaseCheck {
            command: Some("volta install @openai/codex@latest".into()),
            ..gone
        };
        assert_eq!(merged(Some(&old), moved).update, None);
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
        updates.read_with(cx, |this, _| {
            assert!(
                this.pending(&this.engine.settings().expect("settings"), &[])
                    .is_empty()
            )
        });
    }

    #[gpui_kit::test]
    fn the_app_check_asks_nothing_while_off(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        engine
            .update_settings(|s| {
                s.set_power_profile(PowerProfile::Performance);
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
            this.look(cx).detach();
            this.reset_app(cx);
        });
        cx.run_until_parked();
        assert!(asked.lock().expect("asked").is_empty());
        engine
            .update_settings(|s| s.check_app_updates = true)
            .expect("save");
        updates.update(cx, |this, cx| this.look(cx).detach());
        cx.run_until_parked();
        // A recent answer is kept.
        updates.update(cx, |this, cx| this.look(cx).detach());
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

    const DAY: i64 = 86_400_000;

    /// Automatic updates on, Codex known to be behind and its day started.
    /// The arguments of every command a fake installer got.
    type Ran = Arc<Mutex<Vec<Vec<String>>>>;

    fn waiting_a_day(cx: &mut TestAppContext) -> (tempfile::TempDir, Engine, Entity<Updates>, Ran) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        engine
            .update_settings(|s| {
                s.auto_update_providers = true;
                s.set_power_profile(PowerProfile::Performance);
            })
            .expect("save");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let tools = fake(Arc::new(AtomicBool::new(true)), ran.clone());
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| this.update_by_itself(0, cx));
        (data, engine, updates, ran)
    }

    #[gpui_kit::test]
    fn a_release_that_did_not_wait_its_day_is_not_installed_by_itself(cx: &mut TestAppContext) {
        let (_data, _engine, updates, ran) = waiting_a_day(cx);
        updates.update(cx, |this, cx| {
            this.update_by_itself(DAY, cx);
            // Published just now: the look before the install finds it.
            this.tools.inspect = Arc::new(|_| release("1.0.0", "3.0.0"));
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty());
        updates.read_with(cx, |this, _| {
            let agent = this.agent(Vendor::Codex).expect("codex");
            assert_eq!(agent.run, Run::Idle);
            assert!(agent.updatable());
        });
    }

    #[gpui_kit::test]
    fn settings_changed_during_the_fresh_look_stop_the_install(cx: &mut TestAppContext) {
        let (_data, engine, updates, ran) = waiting_a_day(cx);
        let turned_off = engine.clone();
        updates.update(cx, |this, cx| {
            this.update_by_itself(DAY, cx);
            this.tools.inspect = Arc::new(move |_| {
                turned_off
                    .update_settings(|s| s.auto_update_providers = false)
                    .expect("save");
                release("1.0.0", "2.0.0")
            });
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "turned off");
        // An update the user asked for still leaves an overridden program alone.
        let overridden = engine.clone();
        updates.update(cx, |this, cx| {
            this.update(Vendor::Codex, false, cx);
            this.tools.inspect = Arc::new(move |_| {
                overridden
                    .update_settings(|s| {
                        s.provider_overrides = vec![perihelion_engine::ProviderOverride {
                            provider_id: "codex".into(),
                            binary_path: Some("/own/codex".into()),
                            extra_args: vec![],
                        }];
                    })
                    .expect("save");
                release("1.0.0", "2.0.0")
            });
        });
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty(), "overridden");
    }

    #[gpui_kit::test]
    fn a_locked_computer_pauses_the_checks_and_automatic_updates(cx: &mut TestAppContext) {
        let (_data, _engine, updates, ran) = waiting_a_day(cx);
        let looks = Arc::new(Mutex::new(0));
        let counted = looks.clone();
        updates.update(cx, |this, cx| {
            this.tools.power = || HostPower {
                locked: true,
                ..Default::default()
            };
            this.tools.inspect = Arc::new(move |_| {
                *counted.lock().expect("looks") += 1;
                release("1.0.0", "2.0.0")
            });
            this.look(cx).detach();
        });
        cx.run_until_parked();
        assert_eq!(*looks.lock().expect("looks"), 0);
        updates.update(cx, |this, cx| this.update_by_itself(DAY, cx));
        cx.run_until_parked();
        assert!(ran.lock().expect("ran").is_empty());
    }

    #[gpui_kit::test]
    fn what_was_known_survives_a_look_that_finds_less(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        let ran = Arc::new(Mutex::new(Vec::new()));
        let updates = cx.update(|cx| shared(&engine, cx));
        let mut tools = fake(Arc::default(), ran.clone());
        // The first command takes the CLI away.
        let commands = ran.clone();
        tools.inspect = Arc::new(move |_| {
            if commands.lock().expect("ran").is_empty() {
                release("1.0.0", "2.0.0")
            } else {
                ReleaseCheck::default()
            }
        });
        updates.update(cx, |this, cx| {
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| this.update(Vendor::Codex, false, cx));
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            let agent = this.agent(Vendor::Codex).expect("codex");
            assert!(agent.updatable(), "Retry stays");
            let check = &agent.check.as_ref().expect("checked").1;
            assert!(check.command.is_some(), "Copy command stays");
            this.update(Vendor::Codex, false, cx);
        });
        cx.run_until_parked();
        assert_eq!(ran.lock().expect("ran").len(), 2);

        // A release that cannot be fetched stays known.
        updates.update(cx, |this, cx| {
            this.tools.inspect = Arc::new(|_| release("1.0.0", "?"));
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.read_with(cx, |this, _| {
            assert!(this.agent(Vendor::Codex).expect("codex").behind());
        });

        // A CLI that is there but Perihelion cannot update says why.
        updates.update(cx, |this, cx| {
            this.tools.inspect = Arc::new(|_| ReleaseCheck {
                update: None,
                ..release("1.0.0", "2.0.0")
            });
            this.update(Vendor::Codex, false, cx);
        });
        cx.run_until_parked();
        updates.read_with(cx, |this, _| {
            let agent = this.agent(Vendor::Codex).expect("codex");
            assert!(matches!(&agent.run, Run::Failed(f) if f.message.contains("changed")));
            assert!(!agent.updatable());
        });
        assert_eq!(ran.lock().expect("ran").len(), 2);
    }

    #[gpui_kit::test]
    fn a_cli_that_runs_on_accounts_is_left_alone_when_all_of_them_are_off(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        let updates = cx.update(|cx| shared(&engine, cx));
        let account = engine
            .add_provider_account("claude-code", "Work")
            .expect("account");
        updates.read_with(cx, |this, _| assert!(this.eligible(Vendor::Claude)));
        // Its terminal row is not listed once it has an account.
        let scope = perihelion_core::provider_scope("claude-code", Some(&account.id));
        engine.set_instance_enabled(&scope, false).expect("off");
        updates.read_with(cx, |this, _| assert!(!this.eligible(Vendor::Claude)));
    }
}

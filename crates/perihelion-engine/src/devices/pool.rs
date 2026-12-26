//! Devices leased from a Simlock gateway the user runs. Opening one takes a
//! lease with `agent-device`, closing it returns the device to the pool, and a
//! lease left behind ends one TTL after its last renewal. Follows T3 Code's
//! `SimlockDeviceHost`.
//!
//! The agent token goes to the gateway in a header, to `agent-device` in its
//! environment and to the loopback proxy on stdin; it is never an argument or a
//! file.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use super::sources::{Host, Remote};
use super::{
    Device, DeviceSource, Env, HubAccess, Listing, Platform, PlatformAvailability, SourceState,
    SourceStatus, host, lock, private_dir, process, toolchain,
};

const PROXY_SCRIPT: &str = include_str!("pool_proxy.cjs");
const CATALOG_TTL: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// The gateway queues a lease request for up to five minutes when all is busy.
const OPEN_TIMEOUT: Duration = Duration::from_secs(7 * 60);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// Keeps a watched but idle device. No length is sent: the lease keeps its own.
const RENEW_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(2 * 60)
};
/// A release on the way out: short when the app quits.
const STOP_RELEASE_TIMEOUT: Duration = Duration::from_secs(10);
const QUIT_RELEASE_TIMEOUT: Duration = Duration::from_secs(1);
const LEASE_ENDED: &str = "This Simlock device is no longer leased. Open it again from the list.";

/// What a pool was set up with.
#[derive(Clone)]
pub(super) struct Setup {
    pub source: DeviceSource,
    /// The gateway's origin, checked when it was saved.
    pub gateway: String,
    pub max_leases: u32,
    pub max_minutes: u32,
    /// The local devices folder.
    pub root: PathBuf,
    pub env: Arc<OnceLock<Env>>,
    /// The saved token, read each time so a new one applies at once.
    pub token: Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>,
    pub may_connect: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Perihelion is quitting.
    pub quitting: Arc<AtomicBool>,
}

#[derive(Clone)]
struct Lease {
    id: String,
    platform: Platform,
    physical: bool,
    name: String,
    version: String,
    session: String,
    dir: PathBuf,
    /// Ending it must not depend on reading the secret again.
    token: String,
}

impl Lease {
    fn device(&self) -> Device {
        Device {
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            platform: self.platform,
            booted: true,
            physical: self.physical,
            source: String::new(),
        }
    }
}

/// A model the pool offers, and what `agent-device` is told to lease it.
#[derive(Clone)]
struct Offer {
    device: Device,
    model: String,
    /// Set for an enrolled phone: two of one model can run different versions.
    os: Option<String>,
}

#[derive(Default)]
struct Leases {
    held: HashMap<String, Lease>,
    /// Opens under way, which count against the limit.
    starting: u32,
}

struct Proxy {
    child: Child,
    keep: Option<ChildStdin>,
    access: HubAccess,
}

impl Proxy {
    fn close(mut self) {
        self.keep.take();
        process::end_group(&mut self.child, Duration::from_millis(200));
    }
}

struct Shared {
    setup: Setup,
    stops: AtomicU64,
    retired: AtomicBool,
    /// Local `npm` and `agent-device` runs, ended at once on a stop.
    running: Mutex<Vec<u32>>,
    leases: Mutex<Leases>,
    offers: Mutex<Option<(Instant, Vec<Offer>)>>,
    proxy: Mutex<Option<Proxy>>,
    /// One proxy start at a time, so `proxy` is never held while Node starts.
    starting: Mutex<()>,
    state: Mutex<SourceState>,
}

pub(super) struct Pool(Arc<Shared>);

impl Pool {
    pub(super) fn new(setup: Setup) -> Self {
        Self(Arc::new(Shared {
            setup,
            stops: AtomicU64::new(0),
            retired: AtomicBool::new(false),
            running: Mutex::default(),
            leases: Mutex::default(),
            offers: Mutex::default(),
            proxy: Mutex::default(),
            starting: Mutex::default(),
            state: Mutex::default(),
        }))
    }
}

/// The saved token, else the one this computer's `agent-device` uses for this
/// very gateway.
pub(super) fn resolve_token(saved: Option<String>, env: &Env, gateway: &str) -> Option<String> {
    saved
        .or_else(|| {
            let machine = env.machine_gateway.as_ref()?;
            let base = machine.base.trim().trim_end_matches('/');
            let origin = |text: &str| Url::parse(text).ok().map(|url| url.origin());
            let theirs = origin(base.strip_suffix("/v1/agent-device")?)?;
            (Some(theirs) == origin(gateway)).then(|| machine.token.trim().to_owned())
        })
        .filter(|token| !token.is_empty())
}

/// Calls the gateway. An error says what went wrong without the gateway's text.
fn call(
    gateway: &str,
    label: &str,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<(u16, Value), String> {
    let unreached = || format!("Could not reach the Simlock gateway at {gateway}.");
    let url = Url::parse(gateway)
        .and_then(|url| url.join(path))
        .map_err(|_| unreached())?;
    let (status, value) = crate::limit_sources::send(method, &url, token, &[], body, timeout)
        .map_err(|_| unreached())?;
    match status {
        200..300 => Ok((status, value)),
        401 | 403 => Err(format!(
            "The Simlock gateway refused the agent token for {label}."
        )),
        0 => Err(unreached()),
        _ => Err(format!(
            "The Simlock gateway at {gateway} answered HTTP {status}."
        )),
    }
}

#[derive(Deserialize)]
struct Catalog {
    platforms: Vec<CatalogPlatform>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogPlatform {
    platform: String,
    model_runtimes: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    model_classes: HashMap<String, String>,
    #[serde(default)]
    model_workers: HashMap<String, Vec<String>>,
    virtual_devices: Option<bool>,
}

// The catalog lists only what a worker can create; enrolled phones are here.
#[derive(Default, Deserialize)]
struct Status {
    #[serde(default)]
    devices: Vec<StatusDevice>,
    #[serde(default)]
    workers: Vec<Worker>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusDevice {
    spec: Spec,
    state: String,
    physical: bool,
    class: Option<String>,
    worker_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    platform: String,
    model: String,
    os_version: String,
}

#[derive(Deserialize)]
struct Worker {
    id: String,
    connection: String,
    drained: bool,
}

fn platform_of(name: &str) -> Option<Platform> {
    match name {
        "ios" => Some(Platform::Ios),
        "android" => Some(Platform::Android),
        _ => None,
    }
}

/// Safe as an argument of `agent-device`, and to show.
fn usable(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && !text.starts_with('-')
        && !text.chars().any(char::is_control)
}

fn offer(platform: Platform, model: &str, version: &str, os: Option<&str>) -> Offer {
    let (slug, shown) = match platform {
        Platform::Ios => ("ios", "iOS"),
        Platform::Android => ("android", "Android"),
    };
    let at = os.map(|os| format!("@{os}")).unwrap_or_default();
    Offer {
        device: Device {
            id: format!("simlock:{slug}{at}:{model}"),
            name: model.to_owned(),
            version: format!("{shown} {version}").trim().to_owned(),
            platform,
            booted: false,
            physical: os.is_some(),
            source: String::new(),
        },
        model: model.to_owned(),
        os: os.map(str::to_owned),
    }
}

fn virtual_offers(catalog: Catalog) -> Vec<Offer> {
    let mut offers = Vec::new();
    for entry in catalog.platforms {
        let Some(platform) = platform_of(&entry.platform) else {
            continue;
        };
        if entry.virtual_devices == Some(false) {
            continue;
        }
        for (model, runtimes) in &entry.model_runtimes {
            let kind = entry.model_classes.get(model).map(String::as_str);
            let nobody = entry.model_workers.get(model).is_some_and(Vec::is_empty);
            let Some(newest) = runtimes.last().filter(|_| !nobody) else {
                continue;
            };
            if matches!(kind, None | Some("phone" | "tablet")) && usable(model) && usable(newest) {
                offers.push(offer(platform, model, newest, None));
            }
        }
    }
    offers
}

/// One per model and version of the phones and tablets a worker can lease now.
fn phone_offers(status: Status) -> Vec<Offer> {
    let workers: Vec<&str> = status
        .workers
        .iter()
        .filter(|w| w.connection == "connected" && !w.drained)
        .map(|w| w.id.as_str())
        .collect();
    let mut offers: Vec<Offer> = Vec::new();
    for device in &status.devices {
        let Spec {
            platform,
            model,
            os_version,
        } = &device.spec;
        let Some(platform) = platform_of(platform) else {
            continue;
        };
        let leasable = device.physical
            && matches!(device.class.as_deref(), None | Some("phone" | "tablet"))
            && matches!(device.state.as_str(), "ready" | "leased" | "reclaiming")
            && device
                .worker_id
                .as_deref()
                .is_none_or(|id| workers.contains(&id))
            && usable(model)
            && usable(os_version);
        if leasable {
            let found = offer(platform, model, os_version, Some(os_version));
            if offers.iter().all(|o| o.device.id != found.device.id) {
                offers.push(found);
            }
        }
    }
    offers
}

/// What the pool offers now.
fn offers(gateway: &str, label: &str, token: &str) -> Result<(Vec<Offer>, bool), String> {
    let get = |path| {
        call(gateway, label, "GET", path, token, None, REQUEST_TIMEOUT).map(|(_, value)| value)
    };
    let unreadable =
        || format!("The Simlock gateway at {gateway} sent an answer Perihelion could not read.");
    let catalog: Catalog = serde_json::from_value(get("/v1/catalog")?).map_err(|_| unreadable())?;
    let mut found = virtual_offers(catalog);
    // Phones are extra: a listing without them is returned, but not kept.
    let phones = get("/v1/status")
        .ok()
        .and_then(|value| serde_json::from_value::<Status>(value).ok());
    let complete = phones.is_some();
    found.extend(phone_offers(phones.unwrap_or_default()));
    Ok((found, complete))
}

fn availability<'a>(
    devices: impl Iterator<Item = &'a Device> + Clone,
) -> Vec<PlatformAvailability> {
    [(Platform::Ios, "iOS"), (Platform::Android, "Android")]
        .into_iter()
        .map(|(platform, name)| PlatformAvailability {
            platform,
            reason: (!devices.clone().any(|d| d.platform == platform))
                .then(|| format!("The pool has no {name} devices.")),
        })
        .collect()
}

/// "Test connection": who the gateway says the token is, and what the pool has.
/// Leases, installs and starts nothing.
pub(super) fn test(gateway: &str, label: &str, token: &str) -> Result<SourceState, String> {
    let (_, identity) = call(
        gateway,
        label,
        "GET",
        "/v1/identity",
        token,
        None,
        REQUEST_TIMEOUT,
    )?;
    let name: String = identity["name"]
        .as_str()
        .ok_or_else(|| {
            format!("The Simlock gateway at {gateway} sent an answer Perihelion could not read.")
        })?
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let (found, _) = offers(gateway, label, token)?;
    Ok(SourceState {
        status: Some(SourceStatus::Ready),
        platforms: availability(found.iter().map(|o| &o.device)),
        note: Some(format!("Accepted as {name}.")),
    })
}

/// What `agent-device` said when it failed.
fn failure(stdout: &str) -> Option<String> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    let error = &value["error"];
    let mut why = vec![error["message"].as_str()?.to_owned()];
    why.extend(error["hint"].as_str().map(str::to_owned));
    if let Some(line) = error["details"]["line"].as_str() {
        let line: String = line.chars().take(300).collect();
        why.push(format!("The daemon answered: {line}"));
    }
    why.extend(error["logPath"].as_str().map(|path| format!("Log: {path}")));
    Some(why.join(" ").chars().take(2000).collect())
}

impl Shared {
    fn env(&self) -> &Env {
        self.setup.env.get_or_init(Env::process)
    }

    fn label(&self) -> &str {
        &self.setup.source.label
    }

    fn gone(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
            || self.setup.quitting.load(Ordering::SeqCst)
            || !(self.setup.may_connect)()
    }

    fn token(&self) -> Result<String, String> {
        let saved = (self.setup.token)()?;
        resolve_token(saved, self.env(), &self.setup.gateway)
            .ok_or_else(|| format!("Add an agent token for {} in Settings.", self.label()))
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), String> {
        let gateway = &self.setup.gateway;
        call(gateway, self.label(), method, path, token, body, timeout)
    }

    /// Node, and `agent-device` installed at its pinned version on first use.
    fn cli(&self, stopped: &dyn Fn() -> bool) -> Result<(PathBuf, PathBuf), String> {
        let env = self.env();
        let node = toolchain::check_node(env.program("node"))?;
        let path = host::tool_path(env, &host::android_sdk(env));
        let npm = AtomicU64::new(0);
        let entry =
            toolchain::ensure_agent_device(&self.setup.root, env.program("npm"), &path, &|pid| {
                npm.store(u64::from(pid), Ordering::SeqCst);
                lock(&self.running).push(pid);
                if stopped() {
                    process::signal_group(pid, "KILL");
                }
            });
        self.ended(&npm);
        Ok((node, entry?))
    }

    /// A run that ended leaves the list: its number may be someone else's next.
    fn ended(&self, pid: &AtomicU64) {
        let pid = pid.load(Ordering::SeqCst);
        lock(&self.running).retain(|other| u64::from(*other) != pid);
    }

    /// Runs `agent-device` for a lease's session.
    fn agent_device(
        &self,
        lease: &Lease,
        args: &[&str],
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let (node, entry) = self.cli(cancelled)?;
        let env = self.env();
        let mut command = Command::new(node);
        command
            .arg(entry)
            .args(args)
            .args(["--session", &lease.session, "--json"])
            .current_dir(&lease.dir)
            .env("PATH", host::tool_path(env, &host::android_sdk(env)));
        for name in [
            "AGENT_DEVICE_CONFIG",
            "AGENT_DEVICE_SESSION",
            "AGENT_DEVICE_DAEMON_BASE_URL",
        ] {
            command.env_remove(name);
        }
        command
            .env(
                "AGENT_DEVICE_DAEMON_BASE_URL",
                format!("{}/v1/agent-device", self.setup.gateway),
            )
            .env("AGENT_DEVICE_DAEMON_AUTH_TOKEN", &lease.token)
            .env("AGENT_DEVICE_STATE_DIR", &lease.dir)
            .env("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0");
        let pid = AtomicU64::new(0);
        let out = process::run_group(
            command,
            None,
            timeout,
            usize::MAX,
            &|started| {
                pid.store(u64::from(started), Ordering::SeqCst);
                lock(&self.running).push(started);
            },
            cancelled,
        );
        self.ended(&pid);
        let out = out?;
        if out.status.success() {
            return Ok(());
        }
        let why = failure(&String::from_utf8_lossy(&out.stdout)).unwrap_or_else(|| {
            format!(
                "agent-device {} failed ({}).",
                args.first().unwrap_or(&""),
                out.status
            )
        });
        Err(why.replace(&lease.token, "•••"))
    }

    fn delete_lease(&self, lease: &Lease, timeout: Duration) {
        let path = format!("/v1/leases/{}", lease.id);
        if let Err(why) = self.call("DELETE", &path, &lease.token, None, timeout) {
            log::warn!("could not release a Simlock lease: {why}");
        }
    }

    /// Ends the lease through its session, or over HTTP when that fails.
    fn release(&self, lease: &Lease) {
        if self
            .agent_device(lease, &["close"], COMMAND_TIMEOUT, &|| false)
            .is_err()
        {
            self.delete_lease(lease, REQUEST_TIMEOUT);
        }
        let _ = std::fs::remove_dir_all(&lease.dir);
    }

    fn take(&self, id: &str) -> Option<Lease> {
        lock(&self.leases).held.remove(id)
    }

    /// Renews until the lease ends on its own or reaches its longest, then
    /// releases it.
    fn renew(self: &Arc<Self>, id: String) {
        let shared = self.clone();
        let stops = self.stops.load(Ordering::SeqCst);
        std::thread::spawn(move || {
            let longest = Duration::from_secs(u64::from(shared.setup.max_minutes) * 60);
            let opened = Instant::now();
            let mut renewed = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let lease = lock(&shared.leases).held.get(&id).cloned();
                let Some(lease) = lease else { return };
                if shared.stops.load(Ordering::SeqCst) != stops {
                    return;
                }
                if opened.elapsed() >= longest {
                    break;
                }
                if renewed.elapsed() < RENEW_EVERY {
                    continue;
                }
                renewed = Instant::now();
                let path = format!("/v1/leases/{}/renew", lease.id);
                let body = json!({});
                let answer = shared.call("POST", &path, &lease.token, Some(&body), REQUEST_TIMEOUT);
                match answer {
                    Ok(_) => {}
                    // The pool ended it: stop listing it.
                    Err(why) if why.ends_with("answered HTTP 404.") => {
                        if let Some(lease) = shared.take(&id) {
                            let _ = std::fs::remove_dir_all(lease.dir);
                        }
                        return;
                    }
                    Err(why) => log::warn!("could not renew a Simlock lease: {why}"),
                }
            }
            if let Some(lease) = shared.take(&id) {
                shared.release(&lease);
            }
        });
    }

    /// Where the running proxy is. Quick: the device view asks on every frame.
    fn proxy_access(&self) -> Option<HubAccess> {
        let mut slot = lock(&self.proxy);
        if slot
            .as_mut()
            .is_some_and(|proxy| !matches!(proxy.child.try_wait(), Ok(None)))
            && let Some(proxy) = slot.take()
        {
            proxy.close();
        }
        slot.as_ref().map(|proxy| proxy.access.clone())
    }

    /// The proxy the device view streams through, started when a lease needs it.
    fn proxy(&self, token: &str, stops: u64) -> Result<(), String> {
        let _one = lock(&self.starting);
        if self.proxy_access().is_some() {
            return Ok(());
        }
        let node = toolchain::check_node(self.env().program("node"))?;
        let local = uuid::Uuid::new_v4().simple().to_string();
        let mut command = Command::new(node);
        command
            .args(["-e", PROXY_SCRIPT])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        process::own_group(&mut command);
        let mut child = command
            .spawn()
            .map_err(|e| format!("The device stream could not start: {e}"))?;
        let config = json!({"gateway": self.setup.gateway, "token": token, "local": local});
        let mut keep = child.stdin.take();
        let told = keep
            .as_mut()
            .is_some_and(|stdin| writeln!(stdin, "{config}").is_ok());
        let (send, port) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || {
                let mut line = String::new();
                let _ = BufReader::new(stdout).read_line(&mut line);
                let _ = send.send(line.trim().parse::<u16>().ok());
            });
        }
        let port = port.recv_timeout(Duration::from_secs(10)).ok().flatten();
        let access = port
            .filter(|_| told)
            .map(|port| HubAccess { port, token: local });
        // A stop counts first and locks then: it finds what is stored here.
        let mut slot = lock(&self.proxy);
        match access {
            Some(access) if self.stops.load(Ordering::SeqCst) == stops => {
                *slot = Some(Proxy {
                    child,
                    keep,
                    access,
                });
                Ok(())
            }
            _ => {
                drop(slot);
                process::end_group(&mut child, Duration::ZERO);
                Err("The device stream could not start.".into())
            }
        }
    }

    fn lease(self: &Arc<Self>, device: &Device, cancel: &AtomicBool) -> Result<Device, String> {
        let stops = self.stops.load(Ordering::SeqCst);
        let stopped =
            || cancel.load(Ordering::SeqCst) || self.stops.load(Ordering::SeqCst) != stops;
        if self.gone() {
            return Err(super::OFF.into());
        }
        {
            let mut leases = lock(&self.leases);
            if let Some(lease) = leases.held.get(&device.id) {
                return Ok(lease.device());
            }
            let most = self.setup.max_leases;
            if leases.held.len() + leases.starting as usize >= most as usize {
                let devices = if most == 1 { "device" } else { "devices" };
                return Err(format!(
                    "{} is limited to {most} {devices} at once. Close one in the Device panel \
                     first.",
                    self.label()
                ));
            }
            leases.starting += 1;
        }
        let opened = self.open_lease(&device.id, stops, &stopped);
        let mut leases = lock(&self.leases);
        leases.starting -= 1;
        let lease = opened?;
        // Under the lock: a stop now finds the lease here.
        if stopped() {
            drop(leases);
            self.release(&lease);
            return Err("Device support stopped while the device was opening.".into());
        }
        let opened = lease.device();
        leases.held.insert(lease.id.clone(), lease);
        drop(leases);
        self.renew(opened.id.clone());
        Ok(opened)
    }

    fn open_lease(
        &self,
        id: &str,
        stops: u64,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Lease, String> {
        let offer = lock(&self.offers)
            .as_ref()
            .and_then(|(_, offers)| offers.iter().find(|o| o.device.id == id).cloned())
            .ok_or(LEASE_ENDED)?;
        let token = self.token()?;
        // Before a device is taken: without a stream it is of no use.
        self.proxy(&token, stops)?;
        let mut suffix = uuid::Uuid::new_v4().simple().to_string();
        suffix.truncate(8);
        let dir = self.dir().join(&suffix);
        private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut lease = Lease {
            id: String::new(),
            platform: offer.device.platform,
            physical: offer.device.physical,
            name: offer.model.clone(),
            version: offer.device.version.clone(),
            session: format!("p-{suffix}"),
            dir,
            token,
        };
        let url = format!("{}/v1/agent-device", self.setup.gateway);
        let platform = match lease.platform {
            Platform::Ios => "ios",
            Platform::Android => "android",
        };
        let mut open = vec!["open", "--platform", platform, "--device", &offer.model];
        if let Some(os) = &offer.os {
            open.extend(["--physical", "--os", os]);
        }
        let leased = self
            .agent_device(
                &lease,
                &["connect", "proxy", "--daemon-base-url", &url],
                COMMAND_TIMEOUT,
                stopped,
            )
            .and_then(|()| self.agent_device(&lease, &open, OPEN_TIMEOUT, stopped))
            .and_then(|()| recorded_lease(&lease.dir, &lease.session));
        match leased {
            Ok(id) => {
                lease.id = id;
                Ok(lease)
            }
            Err(why) => {
                // A failed or interrupted open may still hold a lease.
                let _ = self.agent_device(&lease, &["close"], REQUEST_TIMEOUT, &|| false);
                let _ = std::fs::remove_dir_all(&lease.dir);
                Err(why)
            }
        }
    }

    fn dir(&self) -> PathBuf {
        self.setup.root.join("simlock").join(&self.setup.source.id)
    }

    fn list(&self) -> Result<Vec<Device>, String> {
        let stops = self.stops.load(Ordering::SeqCst);
        let stopped = || self.stops.load(Ordering::SeqCst) != stops;
        if self.gone() {
            return Err(super::OFF.into());
        }
        self.cli(&stopped)?;
        let token = self.token()?;
        let cached = lock(&self.offers)
            .clone()
            .filter(|(at, _)| at.elapsed() < CATALOG_TTL);
        let found = match cached {
            Some((_, found)) => found,
            None => {
                let gateway = &self.setup.gateway;
                let (found, complete) = offers(gateway, self.label(), &token)?;
                // An empty platform is usually workers reconnecting: not kept.
                let now = Instant::now();
                let at = if complete && !found.is_empty() {
                    now
                } else {
                    now.checked_sub(CATALOG_TTL).unwrap_or(now)
                };
                *lock(&self.offers) = Some((at, found.clone()));
                found
            }
        };
        let held: Vec<Lease> = lock(&self.leases).held.values().cloned().collect();
        if !held.is_empty() {
            self.proxy(&token, stops)?;
        }
        let mut devices: Vec<Device> = found.into_iter().map(|o| o.device).collect();
        devices.extend(held.iter().map(Lease::device));
        super::list::sort(&mut devices);
        Ok(devices)
    }
}

/// The lease `agent-device` recorded for the session.
fn recorded_lease(dir: &Path, session: &str) -> Result<String, String> {
    let file = dir
        .join("remote-connections")
        .join(format!("{session}.json"));
    let id = std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|record| record["leaseId"].as_str().map(str::to_owned));
    // It goes into a URL path.
    id.filter(|id| {
        !id.starts_with('.')
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    })
    .filter(|id| !id.is_empty())
    .ok_or_else(|| "agent-device recorded no Simlock lease.".to_owned())
}

impl Remote for Pool {
    fn label(&self) -> String {
        self.0.label().to_owned()
    }

    fn source(&self) -> Option<&DeviceSource> {
        Some(&self.0.setup.source)
    }

    fn pooled(&self) -> bool {
        true
    }

    fn retire(&self) {
        self.0.retired.store(true, Ordering::SeqCst);
    }

    fn list(&self) -> Result<Listing, String> {
        lock(&self.0.state).status = Some(SourceStatus::Starting);
        let listed = self.0.list();
        let mut state = lock(&self.0.state);
        match listed {
            Ok(devices) => {
                *state = SourceState {
                    status: Some(SourceStatus::Ready),
                    platforms: availability(devices.iter()),
                    note: None,
                };
                Ok(Listing {
                    devices,
                    ..Listing::default()
                })
            }
            Err(why) => {
                state.status = Some(SourceStatus::Failed(why.clone()));
                Err(why)
            }
        }
    }

    fn access(&self) -> Option<HubAccess> {
        self.0.proxy_access()
    }

    // There is no `adb` or `simctl` to run on a leased device.
    fn tools(&self) -> Option<Arc<dyn super::Tools>> {
        None
    }

    fn state(&self) -> SourceState {
        lock(&self.0.state).clone()
    }

    fn host(&self) -> Result<Host, String> {
        Err("This device does not support that.".into())
    }

    fn open(&self, device: &Device, cancel: &AtomicBool) -> Result<Device, String> {
        self.0.lease(device, cancel)
    }

    fn shutdown(&self, device: &Device) -> Result<(), String> {
        if let Some(lease) = self.0.take(&device.id) {
            self.0.release(&lease);
        }
        Ok(())
    }

    fn begin_stop(&self) -> Box<dyn FnOnce() + Send> {
        let shared = self.0.clone();
        shared.stops.fetch_add(1, Ordering::SeqCst);
        for pid in lock(&shared.running).drain(..) {
            process::signal_group(pid, "KILL");
        }
        let held: Vec<Lease> = lock(&shared.leases).held.drain().map(|(_, l)| l).collect();
        let proxy = lock(&shared.proxy).take();
        *lock(&shared.offers) = None;
        lock(&shared.state).status = None;
        Box::new(move || {
            if let Some(proxy) = proxy {
                proxy.close();
            }
            let timeout = if shared.setup.quitting.load(Ordering::SeqCst) {
                QUIT_RELEASE_TIMEOUT
            } else {
                STOP_RELEASE_TIMEOUT
            };
            std::thread::scope(|scope| {
                for lease in &held {
                    let shared = &shared;
                    scope.spawn(move || {
                        shared.delete_lease(lease, timeout);
                        let _ = std::fs::remove_dir_all(&lease.dir);
                    });
                }
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::super::DeviceSourceKind;
    use super::*;

    /// A pool whose `node` and `npm` are the scripts given.
    fn pool(dir: &Path, node: &str) -> Pool {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let npm = "mkdir -p \"$3/node_modules/agent-device/bin\"\n\
                   echo entry > \"$3/node_modules/agent-device/bin/agent-device.mjs\"";
        for (name, body) in [("node", node), ("npm", npm)] {
            let path = bin.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let env = Env {
            path: std::env::join_paths([bin, "/bin".into(), "/usr/bin".into()]).unwrap(),
            home: dir.join("home"),
            ..Env::default()
        };
        Pool::new(Setup {
            source: DeviceSource::new(
                "Lab",
                DeviceSourceKind::Simlock {
                    gateway_url: "http://127.0.0.1:9".into(),
                    max_leases: 1,
                    max_lease_minutes: 60,
                },
            ),
            gateway: "http://127.0.0.1:9".into(),
            max_leases: 1,
            max_minutes: 60,
            root: dir.join("devices"),
            env: Arc::new(OnceLock::from(env)),
            token: Arc::new(|| Ok(None)),
            may_connect: Arc::new(|| true),
            quitting: Arc::default(),
        })
    }

    #[test]
    fn an_install_that_ended_is_not_signalled_later() {
        let dir = tempfile::tempdir().unwrap();
        let pool = pool(dir.path(), "echo v22.12.0");
        pool.0.cli(&|| false).unwrap();
        assert!(lock(&pool.0.running).is_empty());
    }

    #[test]
    fn a_proxy_that_starts_holds_nothing_the_screen_asks_for() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let node = format!(
            "[ \"$1\" = --version ] && {{ echo v22.12.0; exit 0; }}\n\
             touch '{}'; sleep 3; echo 45555; cat > /dev/null",
            marker.display()
        );
        let pool = pool(dir.path(), &node);
        let shared = pool.0.clone();
        let started = std::thread::spawn(move || shared.proxy("token", 0));
        while !marker.exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let asked = Instant::now();
        assert_eq!(pool.access(), None);
        assert!(asked.elapsed() < Duration::from_secs(1));
        started.join().unwrap().unwrap();
        assert_eq!(pool.access().unwrap().port, 45555);
        pool.begin_stop()();
        assert_eq!(pool.access(), None);
    }
}

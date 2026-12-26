//! Agents from the ACP Registry.
//!
//! The registry (<https://agentclientprotocol.com/rfds/acp-agent-registry>)
//! is one JSON file listing ACP agents and how to get each one: a prebuilt
//! archive per platform (`binary`), a Node package run with `npx`, or a Python
//! package run with `uvx`. Perihelion reads that file, lets the user add an agent,
//! and keeps the agent as a custom provider marked with where it came from
//! ([`RegistryInstall`]), so it shows up beside the built-in agents and runs
//! through the same code.
//!
//! Prebuilt archives are downloaded (with `curl`), checked against the
//! registry's `sha256` when it gives one, and unpacked below
//! `<data dir>/registry/<agent id>/<version>`. Package agents need nothing on
//! disk: `npx` and `uvx` fetch them when they start.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use perihelion_acp::{AgentEvent, AuthMethod};
use perihelion_core::now_ms;
use serde::{Deserialize, Serialize};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::settings::CustomProviderConfig;

/// Where the registry lives. `PERIHELION_ACP_REGISTRY_URL` overrides it (an
/// `https://` URL or a local file path), for testing a registry of your own.
pub const ACP_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// Settings key of the last registry Perihelion read, kept for offline use.
const CACHE_KEY: &str = "acp_registry_cache";

/// Provider ids of registry agents start with this, so they never clash with
/// a built-in preset or a hand-made custom provider.
pub const REGISTRY_PROVIDER_PREFIX: &str = "registry-";

/// How long reading the registry may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// How long downloading one archive may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// How long an `authenticate` request may wait for the user to finish the
/// agent's own sign-in (often a browser page).
pub const AGENT_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);

/// Registry agents that Perihelion already ships as a built-in preset, with that
/// preset's id. They are listed but not offered for adding: the built-in one
/// already runs (with Perihelion's own accounts where that applies).
const BUILT_IN: [(&str, &str); 8] = [
    ("claude-acp", "claude-code"),
    ("codex-acp", "codex"),
    ("gemini", "gemini"),
    ("opencode", "opencode"),
    ("cursor", "cursor"),
    ("pi-acp", "pi"),
    ("antigravity-acp", "antigravity"),
    ("muse-code", "muse"),
];

/// The registry file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistry {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub agents: Vec<RegistryAgent>,
}

/// One agent of the registry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryAgent {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub distribution: Distribution,
}

/// The ways to get an agent; at least one is set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Distribution {
    /// Prebuilt archives by platform (`darwin-aarch64`, `linux-x86_64`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<BTreeMap<String, BinaryTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npx: Option<PackageDistribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uvx: Option<PackageDistribution>,
}

/// A prebuilt archive for one platform.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryTarget {
    /// Download URL of the archive.
    pub archive: String,
    /// Program to run, relative to the unpacked archive.
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Hex SHA-256 of the archive, when the registry gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// A package run by `npx` or `uvx`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageDistribution {
    /// Package name, optionally with a version (`pkg@1.2.3`).
    pub package: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// How a registry agent is installed and started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    /// A prebuilt archive, unpacked in Perihelion's data directory.
    Binary,
    /// A Node package, started with `npx -y`.
    Npx,
    /// A Python package, started with `uvx`.
    Uvx,
}

impl InstallMethod {
    /// Short label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            InstallMethod::Binary => "binary",
            InstallMethod::Npx => "npx",
            InstallMethod::Uvx => "uvx",
        }
    }

    /// The program that has to be on the machine for this method, if any.
    pub fn runtime(self) -> Option<&'static str> {
        match self {
            InstallMethod::Binary => None,
            InstallMethod::Npx => Some("npx"),
            InstallMethod::Uvx => Some("uvx"),
        }
    }
}

/// Marks a custom provider as added from the registry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryInstall {
    /// The agent's registry id.
    pub agent_id: String,
    /// The registry version that was added.
    pub version: String,
    pub method: InstallMethod,
    /// Where the archive was unpacked, for [`InstallMethod::Binary`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    #[serde(default)]
    pub description: String,
}

/// What [`Engine::acp_registry`] returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryListing {
    pub registry: AcpRegistry,
    /// When the registry was read (ms since the epoch).
    pub fetched_at: i64,
    /// Reading it failed and this is the last copy Perihelion kept. Not stored.
    #[serde(skip)]
    pub stale_reason: Option<String>,
}

/// One registry agent as the UI shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryEntry {
    pub agent: RegistryAgent,
    /// How Perihelion would install it on this machine; `None` when the registry
    /// has nothing for this platform.
    pub method: Option<InstallMethod>,
    /// The runtime the method needs and that isn't installed (`npx`, `uvx`).
    pub missing_runtime: Option<&'static str>,
    /// Version currently added, if any.
    pub installed_version: Option<String>,
    /// The built-in preset this agent already is, if any.
    pub built_in: Option<&'static str>,
}

impl RegistryEntry {
    /// Added, but the registry has a different version now.
    pub fn has_update(&self) -> bool {
        self.installed_version
            .as_deref()
            .is_some_and(|v| v != self.agent.version)
    }
}

/// Parses the registry file.
pub fn parse_registry(json: &str) -> Result<AcpRegistry> {
    serde_json::from_str(json)
        .map_err(|e| Error::Invalid(format!("the ACP Registry could not be read: {e}")))
}

/// The registry's platform key of this machine, such as `darwin-aarch64`.
pub fn current_target() -> Option<&'static str> {
    target_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn target_for(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "aarch64") => "darwin-aarch64",
        ("macos", "x86_64") => "darwin-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("linux", "x86_64") => "linux-x86_64",
        ("windows", "aarch64") => "windows-aarch64",
        ("windows", "x86_64") => "windows-x86_64",
        _ => return None,
    })
}

/// The built-in preset id of registry agent `agent_id`, if Perihelion ships one.
pub fn built_in_preset(agent_id: &str) -> Option<&'static str> {
    BUILT_IN
        .iter()
        .find(|(registry, _)| *registry == agent_id)
        .map(|(_, preset)| *preset)
}

/// The provider id Perihelion gives registry agent `agent_id`.
pub fn registry_provider_id(agent_id: &str) -> String {
    format!("{REGISTRY_PROVIDER_PREFIX}{agent_id}")
}

/// Registry ids are lowercase letters, digits and hyphens, starting with a
/// letter. They become directory names, so nothing else is accepted.
fn valid_agent_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && id.len() <= 64
}

/// Picks how to install `agent` on `target`: a prebuilt archive when there is
/// one (it needs nothing else), then whichever package runner is installed,
/// then any package method (reported with its missing runtime).
pub fn pick_method(
    agent: &RegistryAgent,
    target: Option<&str>,
    has_program: impl Fn(&str) -> bool,
) -> Option<InstallMethod> {
    let dist = &agent.distribution;
    if let (Some(binary), Some(target)) = (&dist.binary, target)
        && binary.contains_key(target)
    {
        return Some(InstallMethod::Binary);
    }
    let packages = [
        (dist.npx.is_some(), InstallMethod::Npx),
        (dist.uvx.is_some(), InstallMethod::Uvx),
    ];
    packages
        .iter()
        .find(|(offered, method)| *offered && method.runtime().is_some_and(&has_program))
        .or_else(|| packages.iter().find(|(offered, _)| *offered))
        .map(|(_, method)| *method)
}

fn env_pairs(env: &BTreeMap<String, String>) -> Vec<(String, String)> {
    env.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// The provider for a package agent (`npx` or `uvx`).
fn package_provider(agent: &RegistryAgent, method: InstallMethod) -> Result<CustomProviderConfig> {
    let (program, mut args, dist) = match method {
        InstallMethod::Npx => (
            "npx",
            vec!["-y".to_owned()],
            agent.distribution.npx.as_ref(),
        ),
        InstallMethod::Uvx => ("uvx", Vec::new(), agent.distribution.uvx.as_ref()),
        InstallMethod::Binary => unreachable!("binary agents are unpacked"),
    };
    let dist = dist.ok_or_else(|| {
        Error::Invalid(format!("{} has no {} package", agent.name, method.label()))
    })?;
    if dist.package.trim().is_empty() || dist.package.starts_with('-') {
        return Err(Error::Invalid(format!(
            "{} lists an invalid package name",
            agent.name
        )));
    }
    args.push(dist.package.clone());
    args.extend(dist.args.iter().cloned());
    Ok(provider_for(
        agent,
        method,
        program.to_owned(),
        args,
        env_pairs(&dist.env),
        None,
    ))
}

fn provider_for(
    agent: &RegistryAgent,
    method: InstallMethod,
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    dir: Option<PathBuf>,
) -> CustomProviderConfig {
    CustomProviderConfig {
        id: registry_provider_id(&agent.id),
        label: agent.name.clone(),
        program,
        args,
        env,
        default_model: "default".to_owned(),
        enabled: true,
        registry: Some(RegistryInstall {
            agent_id: agent.id.clone(),
            version: agent.version.clone(),
            method,
            dir,
            description: agent.description.clone(),
        }),
    }
}

/// `cmd` from the registry as a path inside the unpacked archive: `./` is
/// dropped; absolute paths and `..` are refused.
fn relative_cmd(cmd: &str) -> Option<PathBuf> {
    let path = Path::new(cmd.trim());
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The kind of archive behind `url`, from its file name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    Tar,
    /// Not an archive: the download is the program itself.
    Raw,
}

fn archive_kind(url: &str) -> ArchiveKind {
    let name = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if name.ends_with(".zip") {
        ArchiveKind::Zip
    } else if [
        ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tbz2", ".tbz", ".tar.zst", ".tar",
    ]
    .iter()
    .any(|ext| name.ends_with(ext))
    {
        ArchiveKind::Tar
    } else {
        ArchiveKind::Raw
    }
}

fn run(mut command: Command, what: &str) -> Result<()> {
    let output = command
        .output()
        .map_err(|e| Error::io(format!("running {what}"), e))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(Error::Invalid(format!(
            "{what} failed: {}",
            stderr.trim().lines().last().unwrap_or("no details")
        )))
    }
}

/// Downloads `url` (`https://` only) to `dest`. A local path is copied, for
/// tests and `PERIHELION_ACP_REGISTRY_URL`.
fn download(url: &str, dest: &Path, timeout: Duration) -> Result<()> {
    if let Some(path) = local_path(url) {
        std::fs::copy(&path, dest)
            .map_err(|e| Error::io(format!("copying {}", path.display()), e))?;
        return Ok(());
    }
    if !url.starts_with("https://") {
        return Err(Error::Invalid(format!(
            "refusing to download {url}: only https:// links are used"
        )));
    }
    let mut command = Command::new("curl");
    command
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--retry", "2", "--max-time"])
        .arg(timeout.as_secs().to_string())
        .arg("--output")
        .arg(dest)
        .arg(url);
    run(command, "downloading with curl")
}

/// `file://` URLs and plain paths, which are read from disk.
fn local_path(url: &str) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        return Some(PathBuf::from(rest));
    }
    (!url.contains("://")).then(|| PathBuf::from(url))
}

fn unpack(kind: ArchiveKind, archive: &Path, dir: &Path, cmd: &Path) -> Result<()> {
    match kind {
        ArchiveKind::Tar => {
            let mut tar = Command::new("tar");
            tar.arg("-xf").arg(archive).arg("-C").arg(dir);
            run(tar, "unpacking with tar")
        }
        ArchiveKind::Zip => {
            // `unzip` is on macOS and most Linux systems; bsdtar (macOS,
            // Windows) reads zip files too.
            let mut unzip = Command::new("unzip");
            unzip.args(["-q", "-o"]).arg(archive).arg("-d").arg(dir);
            run(unzip, "unpacking with unzip").or_else(|_| {
                let mut tar = Command::new("tar");
                tar.arg("-xf").arg(archive).arg("-C").arg(dir);
                run(tar, "unpacking with tar")
            })
        }
        ArchiveKind::Raw => {
            let target = dir.join(cmd);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| Error::io(format!("creating {}", parent.display()), e))?;
            }
            std::fs::copy(archive, &target)
                .map_err(|e| Error::io(format!("copying to {}", target.display()), e))?;
            Ok(())
        }
    }
}

/// `cmd` inside `dir`; archives that wrap everything in one top folder are
/// searched (up to three levels) for a file with the same name.
fn find_program(dir: &Path, cmd: &Path) -> Option<PathBuf> {
    let direct = dir.join(cmd);
    if direct.is_file() {
        return Some(direct);
    }
    let name = cmd.file_name()?;
    let mut level = vec![dir.to_path_buf()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for folder in level {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    let nested = path.join(cmd);
                    if nested.is_file() {
                        return Some(nested);
                    }
                    next.push(path);
                } else if path.file_name() == Some(name) {
                    return Some(path);
                }
            }
        }
        level = next;
    }
    None
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta =
        std::fs::metadata(path).map_err(|e| Error::io(format!("reading {}", path.display()), e))?;
    let mut perms = meta.permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(path, perms)
        .map_err(|e| Error::io(format!("making {} executable", path.display()), e))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

/// Downloads and unpacks `target` into `root/<version>`, replacing any other
/// version there. Returns the version directory and the program in it.
fn install_binary(root: &Path, version: &str, target: &BinaryTarget) -> Result<(PathBuf, PathBuf)> {
    let cmd = relative_cmd(&target.cmd).ok_or_else(|| {
        Error::Invalid(format!(
            "the registry's command `{}` must be a path inside the archive",
            target.cmd
        ))
    })?;
    let version_dir_name = sanitize_version(version);
    std::fs::create_dir_all(root)
        .map_err(|e| Error::io(format!("creating {}", root.display()), e))?;
    let staging = root.join(format!(
        ".staging-{}-{}",
        version_dir_name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .map_err(|e| Error::io(format!("creating {}", staging.display()), e))?;
    let result = (|| {
        let archive = root.join(format!(".download-{}", std::process::id()));
        download(&target.archive, &archive, DOWNLOAD_TIMEOUT)?;
        let checked = match &target.sha256 {
            Some(expected) => {
                let bytes = std::fs::read(&archive)
                    .map_err(|e| Error::io(format!("reading {}", archive.display()), e))?;
                let actual = crate::sha256::hex(&bytes);
                if actual.eq_ignore_ascii_case(expected.trim()) {
                    Ok(())
                } else {
                    Err(Error::Invalid(format!(
                        "the download does not match the registry's checksum (expected {expected}, got {actual})"
                    )))
                }
            }
            None => Ok(()),
        };
        let unpacked =
            checked.and_then(|()| unpack(archive_kind(&target.archive), &archive, &staging, &cmd));
        let _ = std::fs::remove_file(&archive);
        unpacked?;
        let program = find_program(&staging, &cmd).ok_or_else(|| {
            Error::Invalid(format!("the archive has no `{}` to run", cmd.display()))
        })?;
        make_executable(&program)?;
        let relative = program
            .strip_prefix(&staging)
            .map(Path::to_path_buf)
            .map_err(|_| Error::Invalid("the program is outside the archive".to_owned()))?;
        Ok(relative)
    })();
    let relative = match result {
        Ok(relative) => relative,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
    };
    let final_dir = root.join(&version_dir_name);
    let _ = std::fs::remove_dir_all(&final_dir);
    std::fs::rename(&staging, &final_dir)
        .map_err(|e| Error::io(format!("moving into {}", final_dir.display()), e))?;
    // Older versions are no longer used.
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path != final_dir && path.is_dir() && !is_staging(&path) {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
    let program = final_dir.join(relative);
    Ok((final_dir, program))
}

fn is_staging(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(".staging-"))
}

/// A version string made safe as a directory name.
fn sanitize_version(version: &str) -> String {
    let cleaned: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_owned();
    if cleaned.is_empty() {
        "current".to_owned()
    } else {
        cleaned
    }
}

/// Environment variables a terminal sign-in method may not set: they change
/// which programs or libraries run, or which servers are trusted.
const UNSAFE_AUTH_ENV: [&str; 12] = [
    "PATH",
    "HOME",
    "SHELL",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONPATH",
    "PYTHONHOME",
    "PYTHONSTARTUP",
    "BASH_ENV",
    "ENV",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Whether a terminal sign-in method may set `key`.
pub fn safe_auth_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    !UNSAFE_AUTH_ENV.contains(&upper.as_str())
        && !upper.starts_with("LD_")
        && !upper.starts_with("DYLD_")
        && !upper.ends_with("_PROXY")
        && !upper.starts_with("NODE_EXTRA_CA")
        && !upper.starts_with("REQUESTS_CA")
        && !upper.starts_with("CURL_CA")
}

impl Engine {
    /// The last registry Perihelion read, if any.
    pub fn cached_acp_registry(&self) -> Option<RegistryListing> {
        let raw = self.inner.store.get_setting(CACHE_KEY).ok().flatten()?;
        serde_json::from_str(&raw).ok()
    }

    /// Reads the ACP Registry and keeps a copy. When reading fails, the last
    /// copy is returned with [`RegistryListing::stale_reason`] set; with no
    /// copy, the error. Blocks (up to 30 seconds): call it off the UI thread.
    pub fn acp_registry(&self) -> Result<RegistryListing> {
        let url = std::env::var("PERIHELION_ACP_REGISTRY_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| ACP_REGISTRY_URL.to_owned());
        match self.read_registry(&url) {
            Ok(registry) => {
                let listing = RegistryListing {
                    registry,
                    fetched_at: now_ms(),
                    stale_reason: None,
                };
                match serde_json::to_string(&listing) {
                    Ok(json) => {
                        if let Err(e) = self.inner.store.set_setting(CACHE_KEY, &json) {
                            log::warn!("could not keep the ACP Registry: {e}");
                        }
                    }
                    Err(e) => log::warn!("could not keep the ACP Registry: {e}"),
                }
                Ok(listing)
            }
            Err(error) => match self.cached_acp_registry() {
                Some(mut cached) => {
                    cached.stale_reason = Some(error.to_string());
                    Ok(cached)
                }
                None => Err(error),
            },
        }
    }

    fn read_registry(&self, url: &str) -> Result<AcpRegistry> {
        let dir = self.inner.data_dir.join("registry");
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::io(format!("creating {}", dir.display()), e))?;
        let file = dir.join(format!(".registry-{}.json", std::process::id()));
        let result = download(url, &file, FETCH_TIMEOUT).and_then(|()| {
            std::fs::read_to_string(&file)
                .map_err(|e| Error::io(format!("reading {}", file.display()), e))
        });
        let _ = std::fs::remove_file(&file);
        parse_registry(&result?)
    }

    /// The registry's agents as the UI shows them: how each would install
    /// here, what is already added, and which ones Perihelion has built in.
    pub fn registry_entries(&self, registry: &AcpRegistry) -> Vec<RegistryEntry> {
        let installed: Vec<RegistryInstall> = self
            .custom_providers()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.registry)
            .collect();
        let target = current_target();
        let mut entries: Vec<RegistryEntry> = registry
            .agents
            .iter()
            .filter(|agent| valid_agent_id(&agent.id))
            .map(|agent| {
                let method = pick_method(agent, target, |p| {
                    perihelion_acp::resolve_program(p).is_some()
                });
                let missing_runtime = method
                    .and_then(InstallMethod::runtime)
                    .filter(|p| perihelion_acp::resolve_program(p).is_none());
                RegistryEntry {
                    agent: agent.clone(),
                    method,
                    missing_runtime,
                    installed_version: installed
                        .iter()
                        .find(|i| i.agent_id == agent.id)
                        .map(|i| i.version.clone()),
                    built_in: built_in_preset(&agent.id),
                }
            })
            .collect();
        entries.sort_by_key(|e| e.agent.name.to_lowercase());
        entries
    }

    /// Adds (or updates) `agent` as a provider: unpacks its archive for this
    /// platform, or sets it up to start through `npx`/`uvx`. Blocks while an
    /// archive downloads: call it off the UI thread.
    pub fn install_registry_agent(&self, agent: &RegistryAgent) -> Result<CustomProviderConfig> {
        if !valid_agent_id(&agent.id) {
            return Err(Error::Invalid(format!(
                "`{}` is not a valid registry agent id",
                agent.id
            )));
        }
        if let Some(preset) = built_in_preset(&agent.id) {
            return Err(Error::Invalid(format!(
                "{} is already built in to Perihelion (as `{preset}`)",
                agent.name
            )));
        }
        let target = current_target();
        let method = pick_method(agent, target, |p| {
            perihelion_acp::resolve_program(p).is_some()
        })
        .ok_or_else(|| {
            Error::Invalid(format!(
                "{} has no build for this computer ({})",
                agent.name,
                target.unwrap_or("unknown platform")
            ))
        })?;
        let provider = match method {
            InstallMethod::Binary => {
                let binary = target
                    .and_then(|t| agent.distribution.binary.as_ref()?.get(t))
                    .ok_or_else(|| Error::Invalid(format!("{} has no archive", agent.name)))?;
                let root = self.registry_root(&agent.id);
                let (dir, program) = install_binary(&root, &agent.version, binary)?;
                provider_for(
                    agent,
                    method,
                    program.to_string_lossy().into_owned(),
                    binary.args.clone(),
                    env_pairs(&binary.env),
                    Some(dir),
                )
            }
            InstallMethod::Npx | InstallMethod::Uvx => {
                let provider = package_provider(agent, method)?;
                // A package agent leaves nothing on disk; drop an archive an
                // earlier version may have unpacked.
                let _ = std::fs::remove_dir_all(self.registry_root(&agent.id));
                provider
            }
        };
        self.upsert_custom_provider(provider.clone())?;
        Ok(provider)
    }

    /// Removes registry agent provider `provider_id` and anything it
    /// unpacked.
    pub fn remove_registry_agent(&self, provider_id: &str) -> Result<()> {
        let providers = self.custom_providers()?;
        let Some(provider) = providers.iter().find(|p| p.id == provider_id) else {
            return Err(Error::not_found("provider", provider_id));
        };
        // First, so an agent that can't be removed keeps its program.
        self.remove_custom_provider(provider_id)?;
        if let Some(install) = &provider.registry
            && valid_agent_id(&install.agent_id)
        {
            let root = self.registry_root(&install.agent_id);
            // The agent is gone either way; a new install replaces what is left.
            if root.exists()
                && let Err(e) = std::fs::remove_dir_all(&root)
            {
                log::warn!("could not remove {}: {e}", root.display());
            }
        }
        Ok(())
    }

    /// The working directory an agent starts in for a sign-in: no project.
    pub(crate) fn sign_in_dir(&self) -> Result<PathBuf> {
        let dir = self.inner.data_dir.join("registry");
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::io(format!("creating {}", dir.display()), e))?;
        Ok(dir)
    }

    fn registry_root(&self, agent_id: &str) -> PathBuf {
        self.inner.data_dir.join("registry").join(agent_id)
    }

    /// Starts `choice` just long enough to read the sign-in methods it
    /// advertises. Blocks (up to a minute): call it off the UI thread.
    pub fn agent_sign_in_methods(&self, choice: &AgentChoice) -> Result<Vec<AuthMethod>> {
        let (connection, _events) = self.connect(choice, &self.sign_in_dir()?)?;
        Ok(connection.auth_methods())
    }

    /// Signs in to `choice` with agent-handled method `method_id` (the agent
    /// runs its own flow, often a browser page) and waits for the answer, up
    /// to `timeout`. Terminal methods are run in a terminal instead.
    pub fn sign_in_agent(
        &self,
        choice: &AgentChoice,
        method_id: &str,
        timeout: Duration,
    ) -> Result<()> {
        let (connection, events) = self.connect(choice, &self.sign_in_dir()?)?;
        if connection
            .auth_methods()
            .iter()
            .any(|m| m.id == method_id && m.terminal.is_some())
        {
            return Err(Error::Invalid(
                "this sign-in method runs in a terminal".to_owned(),
            ));
        }
        connection.authenticate(method_id)?;
        let deadline = Instant::now() + timeout;
        loop {
            match events.try_recv() {
                Ok(AgentEvent::Authenticated { .. }) => return Ok(()),
                Ok(AgentEvent::Error { message }) => {
                    return Err(Error::Invalid(format!("sign-in failed: {message}")));
                }
                Ok(AgentEvent::Exited { code }) => {
                    return Err(Error::Invalid(format!(
                        "the agent quit during sign-in (exit code {})",
                        code.map_or_else(|| "none".to_owned(), |c| c.to_string())
                    )));
                }
                Ok(_) => {}
                Err(async_channel::TryRecvError::Closed) => {
                    return Err(Error::Invalid("the agent quit during sign-in".to_owned()));
                }
                Err(async_channel::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        return Err(Error::Invalid(format!(
                            "sign-in did not finish within {} minutes",
                            timeout.as_secs() / 60
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "version": "1.0.0",
      "agents": [
        {"id": "amp-acp", "name": "Amp", "version": "0.9.0", "description": "Amp",
         "distribution": {"binary": {
            "darwin-aarch64": {"archive": "https://x/amp.tar.gz", "cmd": "./amp-acp", "sha256": "ab"},
            "linux-x86_64": {"archive": "https://x/amp-linux.tar.gz", "cmd": "./amp-acp"}
         }}},
        {"id": "auggie", "name": "Auggie", "version": "1.0.0", "description": "Augment",
         "distribution": {"npx": {"package": "@augmentcode/auggie@1.0.0", "args": ["--acp"],
            "env": {"AUGMENT_MODE": "acp"}}}},
        {"id": "fast-agent", "name": "fast-agent", "version": "0.3.0", "description": "Py",
         "distribution": {"uvx": {"package": "fast-agent-acp==0.3.0"}}},
        {"id": "kilo", "name": "Kilo", "version": "2.0.0", "description": "both",
         "distribution": {"binary": {"windows-x86_64": {"archive": "https://x/k.zip", "cmd": "k.exe"}},
            "npx": {"package": "@kilocode/cli"}}},
        {"id": "claude-acp", "name": "Claude Agent", "version": "0.3.0", "description": "c",
         "distribution": {"npx": {"package": "@agentclientprotocol/claude-agent-acp"}}}
      ],
      "extensions": []
    }"#;

    fn agent(registry: &AcpRegistry, id: &str) -> RegistryAgent {
        registry.agents.iter().find(|a| a.id == id).unwrap().clone()
    }

    #[test]
    fn parses_the_registry_format() {
        let registry = parse_registry(SAMPLE).unwrap();
        assert_eq!(registry.version, "1.0.0");
        assert_eq!(registry.agents.len(), 5);
        let amp = agent(&registry, "amp-acp");
        let binary = amp.distribution.binary.unwrap();
        assert_eq!(binary["darwin-aarch64"].sha256.as_deref(), Some("ab"));
        assert_eq!(binary["linux-x86_64"].cmd, "./amp-acp");
        assert!(parse_registry("{not json").is_err());
    }

    #[test]
    fn platform_keys_match_the_registry() {
        assert_eq!(target_for("macos", "aarch64"), Some("darwin-aarch64"));
        assert_eq!(target_for("linux", "x86_64"), Some("linux-x86_64"));
        assert_eq!(target_for("windows", "aarch64"), Some("windows-aarch64"));
        assert_eq!(target_for("freebsd", "x86_64"), None);
    }

    #[test]
    fn prefers_a_binary_then_an_installed_runner() {
        let registry = parse_registry(SAMPLE).unwrap();
        let has_all = |_: &str| true;
        let has_none = |_: &str| false;
        let amp = agent(&registry, "amp-acp");
        assert_eq!(
            pick_method(&amp, Some("darwin-aarch64"), has_none),
            Some(InstallMethod::Binary)
        );
        assert_eq!(pick_method(&amp, Some("darwin-x86_64"), has_all), None);
        let kilo = agent(&registry, "kilo");
        assert_eq!(
            pick_method(&kilo, Some("darwin-aarch64"), has_all),
            Some(InstallMethod::Npx)
        );
        assert_eq!(
            pick_method(&kilo, Some("windows-x86_64"), has_all),
            Some(InstallMethod::Binary)
        );
        let both = RegistryAgent {
            distribution: Distribution {
                npx: Some(PackageDistribution::default()),
                uvx: Some(PackageDistribution::default()),
                binary: None,
            },
            ..RegistryAgent::default()
        };
        assert_eq!(
            pick_method(&both, None, |p| p == "uvx"),
            Some(InstallMethod::Uvx)
        );
        assert_eq!(pick_method(&both, None, has_none), Some(InstallMethod::Npx));
    }

    #[test]
    fn package_agents_start_through_their_runner() {
        let registry = parse_registry(SAMPLE).unwrap();
        let auggie = package_provider(&agent(&registry, "auggie"), InstallMethod::Npx).unwrap();
        assert_eq!(auggie.id, "registry-auggie");
        assert_eq!(auggie.program, "npx");
        assert_eq!(auggie.args, ["-y", "@augmentcode/auggie@1.0.0", "--acp"]);
        assert_eq!(auggie.env, [("AUGMENT_MODE".to_owned(), "acp".to_owned())]);
        assert_eq!(auggie.registry.as_ref().unwrap().method, InstallMethod::Npx);
        let fast = package_provider(&agent(&registry, "fast-agent"), InstallMethod::Uvx).unwrap();
        assert_eq!(fast.program, "uvx");
        assert_eq!(fast.args, ["fast-agent-acp==0.3.0"]);
        let mut bad = agent(&registry, "auggie");
        bad.distribution.npx.as_mut().unwrap().package = "--eval=x".into();
        assert!(package_provider(&bad, InstallMethod::Npx).is_err());
    }

    #[test]
    fn commands_stay_inside_the_archive() {
        assert_eq!(relative_cmd("./amp-acp"), Some(PathBuf::from("amp-acp")));
        assert_eq!(relative_cmd("bin/agent"), Some(PathBuf::from("bin/agent")));
        assert_eq!(relative_cmd("../evil"), None);
        assert_eq!(relative_cmd("/usr/bin/env"), None);
        assert_eq!(relative_cmd("./"), None);
    }

    #[test]
    fn archive_kinds_come_from_the_file_name() {
        assert_eq!(archive_kind("https://x/a.tar.gz"), ArchiveKind::Tar);
        assert_eq!(archive_kind("https://x/a.TGZ?x=1"), ArchiveKind::Tar);
        assert_eq!(archive_kind("https://x/a.zip"), ArchiveKind::Zip);
        assert_eq!(archive_kind("https://x/agent"), ArchiveKind::Raw);
    }

    #[test]
    fn ids_and_versions_are_safe_names() {
        assert!(valid_agent_id("amp-acp"));
        assert!(!valid_agent_id("../x"));
        assert!(!valid_agent_id("Amp"));
        assert!(!valid_agent_id("1abc"));
        assert_eq!(sanitize_version("1.2.3"), "1.2.3");
        assert_eq!(sanitize_version("../../x"), "_.._x");
        assert_eq!(sanitize_version(""), "current");
    }

    #[test]
    fn terminal_sign_in_may_not_change_program_lookup() {
        assert!(safe_auth_env("ACP_INTERACTIVE_LOGIN"));
        assert!(!safe_auth_env("PATH"));
        assert!(!safe_auth_env("dyld_insert_libraries"));
        assert!(!safe_auth_env("LD_PRELOAD"));
        assert!(!safe_auth_env("HTTPS_PROXY"));
        assert!(!safe_auth_env("NODE_OPTIONS"));
    }

    #[test]
    fn https_only_for_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let err = download("http://x/a", &dir.path().join("a"), FETCH_TIMEOUT).unwrap_err();
        assert!(err.to_string().contains("https"), "{err}");
    }

    #[cfg(unix)]
    fn make_tarball(dir: &Path, wrap: Option<&str>) -> PathBuf {
        let content = dir.join("content");
        let inner = match wrap {
            Some(top) => content.join(top),
            None => content.clone(),
        };
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("my-agent"), "#!/bin/sh\necho hi\n").unwrap();
        let archive = dir.join("agent.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&content)
            .arg(".")
            .status()
            .unwrap();
        assert!(status.success());
        archive
    }

    #[cfg(unix)]
    #[test]
    fn binary_install_checks_the_checksum_and_finds_the_program() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let archive = make_tarball(dir.path(), Some("my-agent-1.0"));
        let sha = crate::sha256::hex(&std::fs::read(&archive).unwrap());
        let root = dir.path().join("registry").join("my-agent");
        let mut target = BinaryTarget {
            archive: archive.to_string_lossy().into_owned(),
            cmd: "./my-agent".into(),
            sha256: Some("00".repeat(32)),
            ..BinaryTarget::default()
        };
        let err = install_binary(&root, "1.0.0", &target).unwrap_err();
        assert!(err.to_string().contains("checksum"), "{err}");
        assert!(!root.join("1.0.0").exists());

        target.sha256 = Some(sha.to_uppercase());
        let (version_dir, program) = install_binary(&root, "1.0.0", &target).unwrap();
        assert_eq!(version_dir, root.join("1.0.0"));
        assert_eq!(program, root.join("1.0.0/my-agent-1.0/my-agent"));
        let mode = std::fs::metadata(&program).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);

        // A new version replaces the old one.
        target.sha256 = None;
        let (next, _) = install_binary(&root, "1.1.0", &target).unwrap();
        assert!(next.exists());
        assert!(!root.join("1.0.0").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn engine_adds_lists_and_removes_registry_agents() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let archive = make_tarball(dir.path(), None);
        let target_key = current_target().unwrap_or("linux-x86_64");
        let json = serde_json::json!({
            "version": "1.0.0",
            "agents": [
                {"id": "my-agent", "name": "My Agent", "version": "2.0.0",
                 "description": "Test agent",
                 "distribution": {"binary": {target_key: {
                    "archive": archive.to_string_lossy(), "cmd": "./my-agent",
                    "args": ["--acp"], "env": {"MY_AGENT": "1"}}}}},
                {"id": "claude-acp", "name": "Claude Agent", "version": "1",
                 "description": "c", "distribution": {"npx": {"package": "x"}}}
            ]
        });
        let registry_file = dir.path().join("registry.json");
        std::fs::write(&registry_file, json.to_string()).unwrap();
        let registry = engine
            .read_registry(&registry_file.to_string_lossy())
            .unwrap();

        let entries = engine.registry_entries(&registry);
        let claude = entries.iter().find(|e| e.agent.id == "claude-acp").unwrap();
        assert_eq!(claude.built_in, Some("claude-code"));
        assert!(engine.install_registry_agent(&claude.agent).is_err());
        let mine = entries.iter().find(|e| e.agent.id == "my-agent").unwrap();
        assert_eq!(mine.installed_version, None);

        if current_target().is_some() {
            let provider = engine.install_registry_agent(&mine.agent).unwrap();
            assert_eq!(provider.args, ["--acp"]);
            assert!(Path::new(&provider.program).is_file());
            let choice = engine
                .agents()
                .into_iter()
                .find(|a| a.id == "registry-my-agent")
                .expect("registry agent is offered");
            assert!(choice.available);
            assert_eq!(choice.label, "My Agent");
            assert_eq!(choice.launch.env, [("MY_AGENT".to_owned(), "1".to_owned())]);
            let entries = engine.registry_entries(&registry);
            let mine = entries.iter().find(|e| e.agent.id == "my-agent").unwrap();
            assert_eq!(mine.installed_version.as_deref(), Some("2.0.0"));
            assert!(!mine.has_update());

            engine.remove_registry_agent("registry-my-agent").unwrap();
            assert!(!dir.path().join("data/registry/my-agent").exists());
            assert!(engine.agents().iter().all(|a| a.id != "registry-my-agent"));
        }
    }

    #[test]
    fn a_failed_read_falls_back_to_the_kept_copy() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let listing = RegistryListing {
            registry: parse_registry(SAMPLE).unwrap(),
            fetched_at: 42,
            stale_reason: None,
        };
        engine
            .inner
            .store
            .set_setting(CACHE_KEY, &serde_json::to_string(&listing).unwrap())
            .unwrap();
        let cached = engine.cached_acp_registry().unwrap();
        assert_eq!(cached.registry.agents.len(), 5);
        assert_eq!(cached.fetched_at, 42);
        assert!(
            engine
                .read_registry(&dir.path().join("missing.json").to_string_lossy())
                .is_err()
        );
    }
}

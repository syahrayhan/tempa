//! Vendor CLI version checks and updates. Neither adapter versions nor ChatGPT
//! subscription versions are vendor CLI releases. No commands or URLs from a
//! network answer are ever run: programs, arguments and package names come from
//! the tables below, and only the path of the installed CLI picks between them.
use crate::shell_env::{Cancel, login_path, resolve_program, run_cancellable, run_with_timeout};
use semver::Version;
use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Vendor {
    Codex,
    Claude,
    Antigravity,
    Muse,
}

impl Vendor {
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "codex" => Some(Self::Codex),
            "claude-code" => Some(Self::Claude),
            "antigravity" => Some(Self::Antigravity),
            "muse" => Some(Self::Muse),
            _ => None,
        }
    }
    /// [`Self::from_id`] for an agent Perihelion can install itself. Muse Code
    /// publishes no install line that Perihelion runs.
    pub fn installer(id: &str) -> Option<Self> {
        Self::from_id(id).filter(|vendor| *vendor != Self::Muse)
    }
    fn cli(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "agy",
            Self::Muse => "muse",
        }
    }
    pub fn guide(self) -> &'static str {
        match self {
            Self::Codex => "https://developers.openai.com/codex/cli/",
            Self::Claude => "https://code.claude.com/docs/en/setup#update-claude-code",
            Self::Antigravity => "https://antigravity.google/docs/cli/reference/",
            Self::Muse => "https://dev.meta.ai/docs/muse-code",
        }
    }
    fn channel(self, latest_channel: bool) -> &'static str {
        match self {
            Self::Claude if !latest_channel => "vendor stable",
            _ => "vendor latest",
        }
    }
    fn endpoint(self, latest_channel: bool) -> Option<&'static str> {
        match self {
            Self::Codex => Some("https://registry.npmjs.org/@openai%2fcodex/latest"),
            Self::Claude if latest_channel => {
                Some("https://downloads.claude.ai/claude-code-releases/latest")
            }
            Self::Claude => Some("https://downloads.claude.ai/claude-code-releases/stable"),
            Self::Antigravity => match (std::env::consts::OS, std::env::consts::ARCH) {
                ("macos", "aarch64") => Some(
                    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/darwin_arm64.json",
                ),
                ("macos", "x86_64") => Some(
                    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/darwin_amd64.json",
                ),
                _ => None,
            },
            Self::Muse => match std::env::var("MUSE_CHANNEL").as_deref() {
                Ok("muse-canary") => Some("https://api.meta.ai/muse-code/channels/muse-canary"),
                Ok("muse-stable" | "") | Err(_) => {
                    Some("https://api.meta.ai/muse-code/channels/muse-stable")
                }
                Ok(_) => None,
            },
        }
    }
}

/// A command that installs the newest release: a program and its arguments,
/// never `sudo`. Only [`Vendor::install_command`] is a shell line, a fixed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Variables added to the inherited environment.
    pub env: Vec<(&'static str, PathBuf)>,
}

impl Vendor {
    fn npm_package(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("@openai/codex"),
            Self::Claude => Some("@anthropic-ai/claude-code"),
            Self::Antigravity | Self::Muse => None,
        }
    }
    /// The vendor's own install line for this system, as T3 Code runs it. It
    /// comes from this table only; show it before running it.
    pub fn install_script(self) -> &'static str {
        if cfg!(windows) {
            match self {
                Self::Codex => {
                    "$env:CODEX_NON_INTERACTIVE='1'; irm https://chatgpt.com/codex/install.ps1 | iex"
                }
                Self::Claude => "irm https://claude.ai/install.ps1 | iex",
                Self::Antigravity => "irm https://antigravity.google/cli/install.ps1 | iex",
                // Not offered, see [`Self::installer`].
                Self::Muse => "",
            }
        } else {
            match self {
                Self::Codex => {
                    "curl -fsSL https://chatgpt.com/codex/install.sh | CODEX_NON_INTERACTIVE=1 sh"
                }
                Self::Claude => "curl -fsSL https://claude.ai/install.sh | bash",
                Self::Antigravity => "curl -fsSL https://antigravity.google/cli/install.sh | bash",
                // Not offered, see [`Self::installer`].
                Self::Muse => "",
            }
        }
    }

    /// [`Self::install_script`] as a command for [`run_update`]. A download
    /// that fails fails the command, not only the shell it is piped into.
    pub fn install_command(self) -> UpdateCommand {
        let (program, args) = if cfg!(windows) {
            (
                "powershell",
                vec![
                    "-NoProfile".to_owned(),
                    "-Command".to_owned(),
                    self.install_script().to_owned(),
                ],
            )
        } else {
            (
                "bash",
                vec![
                    "-c".to_owned(),
                    format!("set -o pipefail; {}", self.install_script()),
                ],
            )
        };
        UpdateCommand {
            program: program.into(),
            args,
            env: Vec::new(),
        }
    }
    /// The Homebrew package of this name, if it is one of the vendor's.
    fn brew_name(self, cask: bool, name: &str) -> Option<&'static str> {
        match (self, cask) {
            (Self::Codex, _) => (name == "codex").then_some("codex"),
            (Self::Claude, true) => ["claude-code", "claude-code@latest"]
                .into_iter()
                .find(|known| *known == name),
            _ => None,
        }
    }
}

/// What installed a CLI, told by the path it was found at.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Npm {
        prefix: String,
    },
    Pnpm {
        home: PathBuf,
    },
    Bun {
        root: PathBuf,
    },
    Brew {
        cask: bool,
        name: &'static str,
        prefix: PathBuf,
    },
    /// The vendor's own installer, updated by the CLI itself.
    Native {
        codex_home: Option<PathBuf>,
    },
    /// An installer Perihelion does not run; the command to copy, when known.
    Manual(Option<String>),
    Unknown,
}

fn text(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The `<prefix>` of `<prefix>/lib/node_modules/<package>/…`.
fn npm_prefix(canonical: &str, package: &str) -> Option<String> {
    let at = canonical.rfind(&format!("/lib/node_modules/{package}/"))?;
    let prefix = &canonical[..at];
    (!prefix.contains("/node_modules/")).then(|| {
        if prefix.is_empty() {
            "/".to_owned()
        } else {
            prefix.to_owned()
        }
    })
}

/// `…/pnpm`, from the path of one of pnpm's global installs.
fn pnpm_home(path: &str) -> Option<PathBuf> {
    let lower = path.to_ascii_lowercase();
    [
        "/.local/share/pnpm/",
        "/library/pnpm/",
        "/local/share/pnpm/",
        "/pnpm/global/",
    ]
    .iter()
    .find_map(|marker| {
        let end = lower.find(marker)? + marker.find("pnpm")? + "pnpm".len();
        Some(PathBuf::from(&path[..end]))
    })
}

/// The Homebrew keg a path lies in: prefix, whether a cask, and its name.
fn keg(canonical: &str) -> Option<(&str, bool, &str)> {
    [("/Caskroom/", true), ("/Cellar/", false)]
        .into_iter()
        .find_map(|(marker, cask)| {
            let (prefix, rest) = canonical.split_once(marker)?;
            let mut parts = rest.split('/');
            let name = parts.next()?;
            parts.next()?;
            parts.next()?;
            Some((prefix, cask, name))
        })
}

/// T3 Code's ownership rules, in its order. `found` is the path on `PATH`,
/// `canonical` what it links to.
fn source(vendor: Vendor, found: &Path, canonical: &Path, home: Option<&Path>) -> Source {
    let (found_text, real) = (text(found), text(canonical));
    let paths = [&found_text, &real];
    let any = |needle: &str| paths.iter().any(|path| path.contains(needle));
    let package = vendor.npm_package();
    let manual = |command: String| Source::Manual(Some(command));
    let mise_node = real.contains("/mise/installs/node/");
    if (any("/mise/installs/") && !mise_node) || any("/mise/shims/") {
        return manual(format!("mise upgrade {}", vendor.cli()));
    }
    if any("/nix/store/") {
        return Source::Manual(None);
    }
    // Only Muse's own launcher has an update channel.
    if vendor == Vendor::Muse {
        return match is_muse_launcher(canonical) {
            true => Source::Native { codex_home: None },
            false => Source::Unknown,
        };
    }
    let npm = package.and_then(|package| npm_prefix(&real, package));
    // The vendor's own installer, unless an npm install hides behind the path.
    let native = match vendor {
        Vendor::Codex => real
            .split_once("/packages/standalone/")
            .map(|(root, _)| Source::Native {
                codex_home: Some(PathBuf::from(root)),
            }),
        Vendor::Claude => (any("/.local/share/claude/") || any("/claude/versions/"))
            .then_some(Source::Native { codex_home: None }),
        Vendor::Antigravity => home
            .is_some_and(|h| canonical == h.join(".local/bin/agy"))
            .then_some(Source::Native { codex_home: None }),
        Vendor::Muse => None,
    };
    if let Some(native) = native.filter(|_| npm.is_none()) {
        return native;
    }
    let Some(package) = package else {
        return Source::Unknown;
    };
    let latest = format!("{package}@latest");
    if paths.iter().any(|p| {
        let p = p.to_lowercase();
        p.contains("/.vite-plus/bin/") || p.contains("/vite-plus/bin/")
    }) {
        return manual(format!("vp i -g {package}"));
    }
    if let Some(bin) = [found, canonical]
        .into_iter()
        .find(|p| p.parent().is_some_and(|d| d.ends_with(".bun/bin")))
        && let Some(root) = bin.parent().and_then(Path::parent)
    {
        return Source::Bun {
            root: root.to_owned(),
        };
    }
    if let Some(home) = paths.iter().find_map(|path| pnpm_home(path)) {
        return Source::Pnpm { home };
    }
    if any("/yarn/global/node_modules/") || any("/yarn/data/global/node_modules/") {
        return manual(format!("yarn global add {latest}"));
    }
    if any("/.volta/") {
        return manual(format!("volta install {latest}"));
    }
    // npm before Homebrew: a global of Homebrew's Node still belongs to npm.
    if let Some(prefix) = npm {
        return Source::Npm { prefix };
    }
    if let Some((prefix, cask, name)) = keg(&real)
        && let Some(name) = vendor.brew_name(cask, name)
    {
        return Source::Brew {
            cask,
            name,
            prefix: PathBuf::from(prefix),
        };
    }
    Source::Unknown
}

fn is_muse_launcher(path: &Path) -> bool {
    // A script, not the program itself, which is far larger.
    path.metadata().is_ok_and(|file| file.len() <= 128 * 1024)
        && std::fs::read_to_string(path)
            .is_ok_and(|s| s.contains("muse-code/launcher-") && s.contains("MUSE_SYNC_UPDATE"))
}

/// The launcher has no `update` command: started with these, it brings its
/// own install up to date first.
const MUSE_UPDATE: [(&str, &str); 3] = [
    ("MUSE_NO_AUTO_UPDATE", "0"),
    ("MUSE_SYNC_UPDATE", "1"),
    ("MUSE_UPDATE_INTERVAL_SECONDS", "0"),
];

/// Muse's `1.2.3-R4.1` as a version whose revision orders as numbers.
fn muse_version(found: Version) -> Version {
    let Some(revision) = found.pre.as_str().strip_prefix('R') else {
        return found;
    };
    let (major, minor) = revision.split_once('.').unwrap_or((revision, "0"));
    match semver::Prerelease::new(&format!("release.{major}.{minor}")) {
        Ok(pre) => Version { pre, ..found },
        Err(_) => found,
    }
}

/// A version as its vendor writes it.
fn written(version: &Version) -> String {
    let text = version.to_string();
    match text.split_once("-release.") {
        Some((number, revision)) => {
            let revision = revision.strip_suffix(".0").unwrap_or(revision);
            format!("{number}-R{revision}")
        }
        None => text,
    }
}

/// pnpm 10 skips unapproved install scripts; the approval flag needs 10.4.
fn pnpm_allows_builds(version: &[u8]) -> bool {
    installed_version(version).is_some_and(|v| v >= Version::new(10, 4, 0))
}

/// The program's name and arguments for `source`; `None` when Perihelion runs
/// nothing for it.
fn invocation(
    vendor: Vendor,
    source: &Source,
    allow_builds: bool,
    release: Option<&Version>,
) -> Option<(&'static str, Vec<String>)> {
    let package = vendor.npm_package().unwrap_or_default();
    let latest = format!("{package}@latest");
    let args = |list: &[&str]| list.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    Some(match source {
        Source::Npm { prefix } => (
            "npm",
            args(&[
                "install",
                "-g",
                "--prefix",
                prefix,
                &format!("--allow-scripts={package}"),
                &latest,
            ]),
        ),
        Source::Pnpm { .. } => {
            // pnpm takes `@latest` to be the newest release old enough for its
            // `minimumReleaseAge`, and reports success; an exact one installs.
            let spec = release.map_or_else(|| latest.clone(), |v| format!("{package}@{v}"));
            let allow = format!("--allow-build={package}");
            let mut list = vec!["add", "-g"];
            if allow_builds {
                list.push(&allow);
            }
            list.push(&spec);
            ("pnpm", args(&list))
        }
        Source::Bun { .. } => ("bun", args(&["i", "-g", &latest])),
        Source::Brew {
            cask: true, name, ..
        } => ("brew", args(&["upgrade", "--cask", name])),
        Source::Brew { name, .. } => ("brew", args(&["upgrade", name])),
        Source::Native { .. } if vendor == Vendor::Muse => (vendor.cli(), args(&["--version"])),
        Source::Native { .. } => (vendor.cli(), args(&["update"])),
        Source::Manual(_) | Source::Unknown => return None,
    })
}

/// The line the user can copy into a terminal.
fn shown(program: &str, args: &[String]) -> String {
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .map(|word| {
            if word.contains(|c: char| c.is_whitespace() || c == '\'') {
                format!("'{}'", word.replace('\'', r"'\''"))
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The command to copy, and the one Perihelion may run itself when its program is
/// found and, for Homebrew, owns the keg.
fn plan(
    vendor: Vendor,
    cli: &Path,
    source: &Source,
    release: Option<&Version>,
) -> (Option<String>, Option<UpdateCommand>) {
    if let Source::Manual(command) = source {
        return (command.clone(), None);
    }
    let allow_builds = matches!(source, Source::Pnpm { .. })
        && probe(resolve_program("pnpm").as_deref(), "--version")
            .is_some_and(|out| pnpm_allows_builds(&out));
    let Some((name, args)) = invocation(vendor, source, allow_builds, release) else {
        return (None, None);
    };
    let mut command = shown(name, &args);
    if vendor == Vendor::Muse {
        let vars: String = MUSE_UPDATE
            .iter()
            .map(|(key, value)| format!("{key}={value} "))
            .collect();
        command.insert_str(0, &vars);
    }
    let program = match source {
        Source::Native { .. } => Some(cli.to_owned()),
        Source::Brew { prefix, .. } => [resolve_program(name), Some(prefix.join("bin/brew"))]
            .into_iter()
            .flatten()
            .find(|brew| {
                probe(Some(brew), "--prefix").is_some_and(|out| {
                    // The keg's path had its links resolved.
                    same_folder(Path::new(String::from_utf8_lossy(&out).trim()), prefix)
                })
            }),
        _ => resolve_program(name),
    };
    let env = match source {
        Source::Bun { root } => vec![("BUN_INSTALL", root.clone())],
        Source::Pnpm { home } => vec![("PNPM_HOME", home.clone())],
        Source::Native {
            codex_home: Some(home),
        } => vec![("CODEX_HOME", home.clone())],
        Source::Native { .. } if vendor == Vendor::Muse => MUSE_UPDATE
            .iter()
            .map(|(key, value)| (*key, PathBuf::from(value)))
            .collect(),
        _ => Vec::new(),
    };
    let update = program.map(|program| UpdateCommand { program, args, env });
    (Some(command), update)
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    real(a) == real(b)
}

/// The `HOME` a CLI is asked its version with: none of the user's, unless it is
/// a mise or volta shim, which finds the version it stands for there.
fn version_home(cli: &Path, home: Option<&Path>) -> PathBuf {
    let cli_text = text(cli);
    let shim = cli_text.contains("/mise/shims/") || cli_text.contains("/.volta/");
    home.filter(|_| shim).map_or_else(
        || {
            let temp = std::env::temp_dir();
            temp.ancestors().last().unwrap_or(Path::new("/")).to_owned()
        },
        Path::to_owned,
    )
}

/// The output of a harmless question to an installer.
fn probe(program: Option<&Path>, arg: &str) -> Option<Vec<u8>> {
    let mut cmd = Command::new(program?);
    cmd.arg(arg)
        .env("PATH", login_path())
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null());
    let out = run_with_timeout(&mut cmd, Duration::from_secs(10)).ok()?;
    out.status.success().then_some(out.stdout)
}

/// Why an update command did not succeed, and what it printed last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFailure {
    pub message: String,
    pub output: String,
}

/// shortcut: one limit for every installer; raise it when a slow link needs it.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

fn lock_path(program: &Path) -> PathBuf {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    // shortcut: the temporary folder is one user's on macOS; where it is shared,
    // a second user cannot open the file and installs without the lock.
    // Tempa may still be installed and takes the lock by this name.
    std::env::temp_dir().join(format!("tempa-update-{name}.lock"))
}

fn open_lock(program: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(program))
}

/// Whether another copy of Perihelion installs with `program` right now.
pub fn installer_busy(program: &Path) -> bool {
    open_lock(program)
        .is_ok_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

/// Holds this installer for one copy of Perihelion; the system lets go of the lock
/// when the file closes or the process ends. `None` where there is no lock to
/// have: an update without it is better than none.
fn lock_installer(
    program: &Path,
    wait: bool,
    cancel: &Cancel,
    progress: &dyn Fn(String),
) -> std::io::Result<Option<std::fs::File>> {
    let Ok(file) = open_lock(program) else {
        return Ok(None);
    };
    let mut said = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) if wait => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            Err(std::fs::TryLockError::Error(_)) => return Ok(None),
        }
        if cancel.cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        if !said {
            progress("Waiting for another copy of Perihelion to finish updating".into());
            said = true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Runs an update command to its end, away from the UI thread. `Ok` means the
/// command exited cleanly; the caller reads the version again to know more.
/// Without `wait` it fails while another copy of Perihelion has the installer.
pub fn run_update(
    update: &UpdateCommand,
    wait: bool,
    cancel: &Cancel,
    progress: &dyn Fn(String),
) -> Result<(), UpdateFailure> {
    let failed = |message: String, output: String| Err(UpdateFailure { message, output });
    let mut cmd = Command::new(&update.program);
    cmd.args(&update.args)
        .envs(update.env.iter().map(|(k, v)| (k, v)))
        .env("PATH", login_path())
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null());
    let outcome = lock_installer(&update.program, wait, cancel, progress)
        .and_then(|_held| run_cancellable(&mut cmd, UPDATE_TIMEOUT, cancel, progress));
    match outcome {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => failed(
            format!("The update command failed ({}).", out.status),
            [out.stdout, out.stderr]
                .iter()
                .map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
            failed("Update cancelled.".into(), String::new())
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => failed(
            "Another copy of Perihelion is updating. Try again when it is done.".into(),
            String::new(),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => failed(
            format!(
                "The update command did not finish within {} minutes.",
                UPDATE_TIMEOUT.as_secs() / 60
            ),
            error.to_string(),
        ),
        Err(error) => failed(
            format!("Could not run the update command: {error}."),
            String::new(),
        ),
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReleaseCheck {
    pub latest_channel: bool,
    pub installed: Option<Version>,
    pub release: Option<Version>,
    /// The update command, to copy.
    pub command: Option<String>,
    /// The same command, when Perihelion can run it.
    pub update: Option<UpdateCommand>,
}
impl ReleaseCheck {
    pub fn is_newer(&self) -> bool {
        self.installed
            .as_ref()
            .zip(self.release.as_ref())
            .is_some_and(|(i, r)| r.cmp_precedence(i) == Ordering::Greater)
    }
    pub fn label(&self, vendor: Vendor) -> String {
        let installed = self
            .installed
            .as_ref()
            .map(written)
            .unwrap_or_else(|| "unknown".into());
        let latest = self
            .release
            .as_ref()
            .map(written)
            .unwrap_or_else(|| "unavailable".into());
        let suffix = if self.is_newer() {
            " · New release"
        } else {
            ""
        };
        format!(
            "Installed: {installed} · {}: {latest}{suffix}",
            vendor.channel(self.latest_channel)
        )
    }
}
fn version(s: &str) -> Option<Version> {
    let token = s.trim().trim_start_matches('v');
    if token.len() > 80 {
        return None;
    }
    Version::parse(token).ok()
}
fn installed_version(bytes: &[u8]) -> Option<Version> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    if text.len() > 256 || text.contains(['\n', '\r']) {
        return None;
    }
    text.split_whitespace().find_map(version)
}
fn parse_release(vendor: Vendor, bytes: &[u8]) -> Option<Version> {
    if bytes.len() > 65536 {
        return None;
    }
    let ver = match vendor {
        Vendor::Claude => version(std::str::from_utf8(bytes).ok()?),
        Vendor::Muse => {
            let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
            // Muse's releases are all revisions, which count as pre-releases.
            let found = muse_version(version(val.get("version")?.as_str()?)?);
            return found.pre.starts_with("release.").then_some(found);
        }
        Vendor::Codex | Vendor::Antigravity => {
            let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
            if vendor == Vendor::Codex && val.get("name")?.as_str()? != "@openai/codex" {
                return None;
            }
            version(val.get("version")?.as_str()?)
        }
    }?;
    ver.pre.is_empty().then_some(ver)
}
fn parse_npm(package: &str, bytes: &[u8]) -> Option<Version> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    (val.get("name")?.as_str()? == package).then_some(())?;
    version(val.get("version")?.as_str()?).filter(|v| v.pre.is_empty())
}
/// A cask's version may carry a build after a comma; a formula's is nested.
fn parse_brew(cask: bool, bytes: &[u8]) -> Option<Version> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let found = if cask {
        val.get("version")?.as_str()?
    } else {
        val.get("versions")?.get("stable")?.as_str()?
    };
    version(found.split(',').next()?).filter(|v| v.pre.is_empty())
}

/// The newest release of the channel this install follows.
fn latest(vendor: Vendor, source: &Source, latest_channel: bool) -> Option<Version> {
    if let Source::Brew { cask, name, .. } = source {
        let kind = if *cask { "cask" } else { "formula" };
        let url = format!("https://formulae.brew.sh/api/{kind}/{name}.json");
        return parse_brew(*cask, &fetch_https(&url, 512 * 1024)?);
    }
    let own_releases = vendor != Vendor::Claude || matches!(source, Source::Native { .. });
    if !own_releases {
        let package = vendor.npm_package()?;
        let url = format!(
            "https://registry.npmjs.org/{}/latest",
            package.replace('/', "%2f")
        );
        return parse_npm(package, &fetch_https(&url, 65536)?);
    }
    parse_release(
        vendor,
        &fetch_https(vendor.endpoint(latest_channel)?, 65536)?,
    )
}

/// Claude Code's own installer follows the channel its settings name.
fn claude_channel_is_latest(settings: Option<&[u8]>) -> bool {
    settings
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .and_then(|val| val.get("autoUpdatesChannel")?.as_str().map(str::to_owned))
        .is_none_or(|channel| channel != "stable")
}

/// A public file over HTTPS. The request names no user, path or project.
pub(crate) fn fetch_https(url: &str, limit: usize) -> Option<Vec<u8>> {
    // System curl, no user curlrc, auth headers, redirects, shell, or downloaded assets.
    #[cfg(unix)]
    let curl = "/usr/bin/curl";
    #[cfg(not(unix))]
    let curl = std::path::PathBuf::from(std::env::var_os("SystemRoot")?).join("System32/curl.exe");
    let mut cmd = Command::new(curl);
    cmd.args([
        "-q",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--fail",
        "--silent",
        "--connect-timeout",
        "3",
        "--max-time",
        "7",
        "--max-filesize",
        &limit.to_string(),
        url,
    ])
    .stdin(Stdio::null());
    let out = run_with_timeout(&mut cmd, Duration::from_secs(8)).ok()?;
    (out.status.success() && out.stdout.len() <= limit).then_some(out.stdout)
}

/// [`check`] of the CLI Perihelion would run: the first of its name on `PATH`.
pub fn check_installed(vendor: Vendor) -> ReleaseCheck {
    resolve_program(vendor.cli())
        .map(|cli| check(vendor, &cli))
        .unwrap_or_default()
}

/// Only for the already-discovered, non-overridden vendor CLI, away from the
/// UI thread. No auth, updater, agent process, or project data is needed.
pub fn check(vendor: Vendor, cli: &Path) -> ReleaseCheck {
    let Some(trusted) = resolve_program(vendor.cli()).filter(|p| p.is_absolute() && p == cli)
    else {
        return ReleaseCheck::default();
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut cmd = Command::new(&trusted);
    cmd.env_clear()
        .arg("--version")
        .current_dir(std::env::temp_dir())
        .env("PATH", login_path())
        .env(
            "HOME",
            match (vendor, &home) {
                // Muse's launcher finds its install there.
                (Vendor::Muse, Some(home)) => home.clone(),
                _ => version_home(&trusted, home.as_deref()),
            },
        )
        .env("MUSE_NO_AUTO_UPDATE", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env("DISABLE_TELEMETRY", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    let installed = run_with_timeout(&mut cmd, Duration::from_secs(3))
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| installed_version(&o.stdout))
        .map(muse_version);
    let found = trusted
        .canonicalize()
        .map(|real| source(vendor, &trusted, &real, home.as_deref()))
        .unwrap_or(Source::Unknown);
    let latest_channel = match (&found, vendor) {
        (Source::Brew { name, .. }, Vendor::Claude) => *name == "claude-code@latest",
        (Source::Native { .. }, Vendor::Claude) => claude_channel_is_latest(
            home.as_deref()
                .and_then(|h| std::fs::read(h.join(".claude/settings.json")).ok())
                .as_deref(),
        ),
        _ => true,
    };
    let release = latest(vendor, &found, latest_channel);
    let (command, update) = plan(vendor, &trusted, &found, release.as_ref());
    ReleaseCheck {
        latest_channel,
        installed,
        release,
        command,
        update,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muse_revisions_order_as_numbers_and_read_as_muse_writes_them() {
        let release = |text: &str| {
            parse_release(
                Vendor::Muse,
                format!(r#"{{"version":"{text}"}}"#).as_bytes(),
            )
        };
        assert!(release("1.2.3").is_none());
        let installed = muse_version(installed_version(b"muse 1.2.3-R9").expect("version"));
        let check = ReleaseCheck {
            latest_channel: true,
            installed: Some(installed),
            release: release("1.2.3-R10.1"),
            ..Default::default()
        };
        assert!(check.is_newer());
        assert_eq!(
            check.label(Vendor::Muse),
            "Installed: 1.2.3-R9 · vendor latest: 1.2.3-R10.1 · New release"
        );
    }

    #[test]
    fn only_muses_launcher_updates_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = dir.path().join("muse");
        let owner = |cli: &Path| source(Vendor::Muse, cli, cli, None);
        std::fs::write(&cli, "#!/bin/sh\n").expect("write");
        assert_eq!(owner(&cli), Source::Unknown);
        std::fs::write(&cli, "#!/bin/sh\n# muse-code/launcher-1 MUSE_SYNC_UPDATE\n")
            .expect("write");
        let (command, update) = plan(Vendor::Muse, &cli, &owner(&cli), None);
        assert_eq!(
            command.as_deref(),
            Some(
                "MUSE_NO_AUTO_UPDATE=0 MUSE_SYNC_UPDATE=1 MUSE_UPDATE_INTERVAL_SECONDS=0 muse --version"
            )
        );
        let update = update.expect("runs the launcher");
        assert_eq!((update.program, update.env.len()), (cli, 3));
        assert_eq!(Vendor::installer("muse"), None);
    }

    #[cfg(unix)]
    #[test]
    fn install_commands_are_fixed_and_fail_with_their_download() {
        for vendor in [Vendor::Codex, Vendor::Claude, Vendor::Antigravity] {
            let command = vendor.install_command();
            assert_eq!(command.program, PathBuf::from("bash"));
            assert!(command.args[1].starts_with("set -o pipefail; curl -fsSL https://"));
            assert!(command.args[1].contains(vendor.install_script()));
            assert!(!command.args[1].contains("sudo"));
        }
    }
    #[test]
    fn official_metadata_only() {
        assert_ne!(
            Vendor::Claude.endpoint(false),
            Vendor::Claude.endpoint(true)
        );
        assert!(parse_release(Vendor::Codex, br#"{"name":"other","version":"3.0.0"}"#).is_none());
        assert!(
            parse_release(
                Vendor::Codex,
                br#"{"name":"@openai/codex","version":"0.10.0","dist":{"tarball":"unused"}}"#
            )
            .is_some()
        );
        assert!(parse_release(Vendor::Claude, b"2.1.4\n").is_some());
        assert!(parse_release(Vendor::Claude, b"2.1.4-beta.1").is_none());
        assert!(
            parse_release(
                Vendor::Antigravity,
                br#"{"version":"1.5.0","url":"ignored"}"#
            )
            .is_some()
        );
        assert!(parse_release(Vendor::Antigravity, br#"{"error":"unauthorized"}"#).is_none());
        assert!(parse_release(Vendor::Claude, &vec![b'a'; 65537]).is_none());
    }
    #[test]
    fn accurate_badges_and_no_guessing() {
        let mut s = ReleaseCheck {
            latest_channel: false,
            installed: installed_version(b"codex-cli 0.9.1\n"),
            release: version("0.10.0"),
            ..Default::default()
        };
        assert!(s.is_newer());
        s.installed = installed_version(b"0.10.0+brew (Claude Code)");
        assert!(!s.is_newer());
        s.installed = None;
        assert!(!s.is_newer());
        assert!(installed_version(b"error\n1.2.3").is_none());
    }
    fn found(vendor: Vendor, on_path: &str, real: &str) -> Source {
        source(
            vendor,
            Path::new(on_path),
            Path::new(real),
            Some(Path::new("/Users/example")),
        )
    }
    fn command(vendor: Vendor, on_path: &str, real: &str) -> Option<String> {
        match found(vendor, on_path, real) {
            Source::Manual(command) => command,
            source => invocation(vendor, &source, true, None).map(|(p, a)| shown(p, &a)),
        }
    }

    #[test]
    fn owner_specific_manual_commands() {
        let same = |vendor, path: &str| command(vendor, path, path);
        assert_eq!(
            same(
                Vendor::Claude,
                "/Users/example/.local/share/claude/versions/2.1.2"
            )
            .as_deref(),
            Some("claude update")
        );
        assert_eq!(same(Vendor::Codex, "/tmp/project/codex"), None);
        assert_eq!(
            same(Vendor::Antigravity, "/tmp/someone/.local/bin/agy"),
            None
        );
        assert_eq!(
            same(Vendor::Antigravity, "/Users/example/.local/bin/agy").as_deref(),
            Some("agy update")
        );
        assert_eq!(
            same(Vendor::Codex, "/opt/homebrew/Caskroom/codex/0.120.0/codex").as_deref(),
            Some("brew upgrade --cask codex")
        );
        assert_eq!(
            same(
                Vendor::Codex,
                "/opt/homebrew/Caskroom/codex-fork/0.120.0/codex"
            ),
            None
        );
    }

    #[test]
    fn each_installer_gets_its_own_command() {
        let npm = "/opt/homebrew/lib/node_modules/@openai/codex/bin/codex.js";
        assert_eq!(
            command(Vendor::Codex, "/opt/homebrew/bin/codex", npm).as_deref(),
            Some(
                "npm install -g --prefix /opt/homebrew --allow-scripts=@openai/codex @openai/codex@latest"
            )
        );
        assert_eq!(
            command(
                Vendor::Codex,
                "/Users/example/.bun/bin/codex",
                "/Users/example/.bun/install/global/node_modules/@openai/codex/bin/codex.js"
            )
            .as_deref(),
            Some("bun i -g @openai/codex@latest")
        );
        assert_eq!(
            found(
                Vendor::Codex,
                "/Users/example/.bun/bin/codex",
                "/Users/example/.bun/install/x"
            ),
            Source::Bun {
                root: "/Users/example/.bun".into()
            }
        );
        assert_eq!(
            command(
                Vendor::Claude,
                "/Users/example/Library/pnpm/claude",
                "/Users/example/Library/pnpm/global/5/x/cli.js"
            )
            .as_deref(),
            Some(
                "pnpm add -g --allow-build=@anthropic-ai/claude-code @anthropic-ai/claude-code@latest"
            )
        );
        assert!(!pnpm_allows_builds(b"10.3.9"));
        assert!(pnpm_allows_builds(b"10.4.0"));
        let standalone = "/Users/example/.codex/packages/standalone/releases/1/bin/codex";
        assert_eq!(
            found(Vendor::Codex, "/Users/example/.local/bin/codex", standalone),
            Source::Native {
                codex_home: Some("/Users/example/.codex".into())
            }
        );
        assert_eq!(
            command(Vendor::Codex, "/x/codex", standalone).as_deref(),
            Some("codex update")
        );
        // An npm install behind a native-looking launcher stays npm's.
        assert!(matches!(
            found(
                Vendor::Claude,
                "/Users/example/.local/share/claude/x",
                "/opt/n/lib/node_modules/@anthropic-ai/claude-code/cli.js"
            ),
            Source::Npm { .. }
        ));
        // A project's own node_modules is nobody's global install.
        assert_eq!(
            found(
                Vendor::Codex,
                "/p/node_modules/.bin/codex",
                "/p/node_modules/@openai/codex/bin/codex.js"
            ),
            Source::Unknown
        );
        for (path, manual) in [
            (
                "/Users/example/.volta/bin/claude",
                Some("volta install @anthropic-ai/claude-code@latest"),
            ),
            (
                "/Users/example/.local/share/mise/shims/claude",
                Some("mise upgrade claude"),
            ),
            ("/nix/store/abc/bin/claude", None),
        ] {
            assert_eq!(command(Vendor::Claude, path, path).as_deref(), manual);
            assert!(
                plan(
                    Vendor::Claude,
                    Path::new(path),
                    &found(Vendor::Claude, path, path),
                    None,
                )
                .1
                .is_none()
            );
        }
        assert_eq!(
            shown("npm", &["--prefix".into(), "/a b".into()]),
            "npm --prefix '/a b'"
        );
    }

    #[test]
    fn release_answers_are_checked_against_what_was_asked() {
        assert_eq!(
            parse_brew(true, br#"{"version":"1.2.3,45"}"#),
            version("1.2.3")
        );
        assert_eq!(
            parse_brew(false, br#"{"versions":{"stable":"0.9.0"}}"#),
            version("0.9.0")
        );
        assert!(parse_npm("@openai/codex", br#"{"name":"evil","version":"9.0.0"}"#).is_none());
        assert!(claude_channel_is_latest(None));
        assert!(!claude_channel_is_latest(Some(
            br#"{"autoUpdatesChannel":"stable"}"#
        )));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_update_keeps_its_output_and_runs_no_shell() {
        let update = |program: &str, args: &[&str]| UpdateCommand {
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            env: vec![("FAKE_HOME", "/nowhere".into())],
        };
        let cancel = Cancel::default();
        let failure = run_update(
            &update("/bin/sh", &["-c", "echo $FAKE_HOME; echo no >&2; exit 3"]),
            true,
            &cancel,
            &|_| {},
        )
        .expect_err("exit 3");
        assert!(failure.message.contains("failed"), "{failure:?}");
        assert_eq!(failure.output, "/nowhere\nno");
        assert!(
            run_update(
                &update("/bin/echo", &["a;", "false"]),
                true,
                &cancel,
                &|_| {}
            )
            .is_ok()
        );
        cancel.cancel();
        assert_eq!(
            run_update(&update("/bin/echo", &[]), true, &cancel, &|_| {})
                .expect_err("cancelled")
                .message,
            "Update cancelled."
        );
    }

    /// pnpm holds `@latest` back by its minimum release age and says it worked.
    #[test]
    fn pnpm_installs_the_release_that_was_found_in_its_own_home() {
        let source = found(
            Vendor::Codex,
            "/Users/example/Library/pnpm/codex",
            "/Users/example/Library/pnpm/global/5/x/bin/codex.js",
        );
        let release = version("2.3.4");
        let (program, args) =
            invocation(Vendor::Codex, &source, false, release.as_ref()).expect("pnpm");
        assert_eq!(shown(program, &args), "pnpm add -g @openai/codex@2.3.4");
        assert_eq!(
            source,
            Source::Pnpm {
                home: "/Users/example/Library/pnpm".into()
            }
        );
        let (_, update) = plan(Vendor::Codex, Path::new("/x/codex"), &source, None);
        if let Some(update) = update {
            assert_eq!(
                update.env,
                [("PNPM_HOME", PathBuf::from("/Users/example/Library/pnpm"))]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_second_copy_waits_for_the_installer() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("ran");
        // A name of its own, so that no real installer's lock is touched.
        let program = dir
            .path()
            .join(format!("fake-installer-{}", std::process::id()));
        std::fs::write(
            &program,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .expect("script");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).expect("mode");
        let update = UpdateCommand {
            program: program.clone(),
            args: Vec::new(),
            env: Vec::new(),
        };
        let other = std::fs::File::create(lock_path(&program)).expect("lock file");
        assert!(!installer_busy(&program));
        other.lock().expect("the other copy holds it");
        assert!(installer_busy(&program));
        // One that started by itself does not wait: by then an agent may work.
        let failure = run_update(&update, false, &Cancel::default(), &|_| {});
        assert!(failure.is_err_and(|f| f.message.starts_with("Another copy")));
        std::thread::scope(|scope| {
            let running = scope.spawn(|| run_update(&update, true, &Cancel::default(), &|_| {}));
            std::thread::sleep(Duration::from_millis(600));
            let ran_early = marker.exists();
            other.unlock().expect("unlock");
            running.join().expect("thread").expect("ran after it");
            assert!(!ran_early, "both installed at once");
        });
        assert!(marker.exists());
        let _ = std::fs::remove_file(lock_path(&program));
    }

    #[test]
    fn only_a_shim_is_asked_with_the_users_home() {
        let home = Path::new("/Users/example");
        for shim in [
            "/Users/example/.volta/bin/claude",
            "/Users/example/.local/share/mise/shims/codex",
        ] {
            assert_eq!(version_home(Path::new(shim), Some(home)), home);
        }
        assert_ne!(
            version_home(Path::new("/opt/homebrew/bin/codex"), Some(home)),
            home
        );
    }
}

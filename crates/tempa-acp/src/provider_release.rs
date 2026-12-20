//! Read-only vendor CLI checks. Neither adapter versions nor ChatGPT subscription
//! versions are vendor CLI releases. No commands/URLs from manifests are run.
use crate::shell_env::{login_path, resolve_program, run_with_timeout};
use semver::Version;
use std::{
    cmp::Ordering,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Vendor {
    Codex,
    Claude,
    Antigravity,
}

impl Vendor {
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "codex" => Some(Self::Codex),
            "claude-code" => Some(Self::Claude),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }
    fn cli(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "agy",
        }
    }
    pub fn guide(self) -> &'static str {
        match self {
            Self::Codex => "https://developers.openai.com/codex/cli/",
            Self::Claude => "https://code.claude.com/docs/en/setup#update-claude-code",
            Self::Antigravity => "https://antigravity.google/docs/cli/reference/",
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
        }
    }
}

/// No custom argument or path is accepted. A guide is still offered for
/// unknown/pinned installs; never guess which package manager owns an executable.
fn upgrade_hint(vendor: Vendor, canonical: &Path, home: Option<&Path>) -> Option<&'static str> {
    let parts: Vec<_> = canonical.iter().filter_map(|s| s.to_str()).collect();
    let cask = |name: &str| {
        ["/opt/homebrew/Caskroom", "/usr/local/Caskroom"]
            .iter()
            .any(|root| canonical.starts_with(Path::new(root).join(name)))
    };
    match vendor {
        Vendor::Codex if cask("codex") => Some("brew upgrade --cask codex"),
        Vendor::Codex
            if parts.ends_with(&["lib", "node_modules", "@openai", "codex", "bin", "codex.js"]) =>
        {
            Some("npm install -g @openai/codex@latest")
        }
        Vendor::Claude if cask("claude-code") => Some("brew upgrade --cask claude-code"),
        Vendor::Claude if cask("claude-code@latest") => {
            Some("brew upgrade --cask claude-code@latest")
        }
        Vendor::Claude
            if home.is_some_and(|h| {
                canonical.parent() == Some(h.join(".local/share/claude/versions").as_path())
            }) =>
        {
            Some("claude update")
        }
        Vendor::Antigravity if home.is_some_and(|h| canonical == h.join(".local/bin/agy")) => {
            Some("agy update")
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReleaseCheck {
    pub latest_channel: bool,
    pub installed: Option<Version>,
    pub release: Option<Version>,
    pub manual_command: Option<&'static str>,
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
            .map(ToString::to_string)
            .unwrap_or_else(|| "unknown".into());
        let latest = self
            .release
            .as_ref()
            .map(ToString::to_string)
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
fn latest(vendor: Vendor, latest_channel: bool) -> Option<Version> {
    let endpoint = vendor.endpoint(latest_channel)?;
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
        "65536",
        endpoint,
    ])
    .stdin(Stdio::null());
    let out = run_with_timeout(&mut cmd, Duration::from_secs(8)).ok()?;
    out.status.success().then_some(())?;
    parse_release(vendor, &out.stdout)
}

/// Only for the already-discovered, non-overridden vendor CLI, away from the
/// UI thread. No auth, updater, agent process, or project data is needed.
pub fn check(vendor: Vendor, cli: &Path) -> ReleaseCheck {
    let Some(trusted) = resolve_program(vendor.cli()).filter(|p| p.is_absolute() && p == cli)
    else {
        return ReleaseCheck::default();
    };
    let mut cmd = Command::new(&trusted);
    cmd.env_clear()
        .arg("--version")
        .current_dir(std::env::temp_dir())
        .env("PATH", login_path())
        .env(
            "HOME",
            std::env::temp_dir()
                .ancestors()
                .last()
                .unwrap_or(Path::new("/")),
        )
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
        .and_then(|o| installed_version(&o.stdout));
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let manual_command = trusted
        .canonicalize()
        .ok()
        .and_then(|path| upgrade_hint(vendor, &path, home.as_deref()));
    let latest_channel = vendor == Vendor::Claude
        && manual_command == Some("brew upgrade --cask claude-code@latest");
    ReleaseCheck {
        latest_channel,
        installed,
        release: latest(vendor, latest_channel),
        manual_command,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            manual_command: None,
        };
        assert!(s.is_newer());
        s.installed = installed_version(b"0.10.0+brew (Claude Code)");
        assert!(!s.is_newer());
        s.installed = None;
        assert!(!s.is_newer());
        assert!(installed_version(b"error\n1.2.3").is_none());
    }
    #[test]
    fn owner_specific_manual_commands() {
        let home = Some(Path::new("/Users/example"));
        assert_eq!(
            upgrade_hint(
                Vendor::Claude,
                Path::new("/Users/example/.local/share/claude/versions/2.1.2"),
                home
            ),
            Some("claude update")
        );
        assert_eq!(
            upgrade_hint(Vendor::Codex, Path::new("/tmp/project/codex"), home),
            None
        );
        assert_eq!(
            upgrade_hint(
                Vendor::Antigravity,
                Path::new("/tmp/someone/.local/bin/agy"),
                home
            ),
            None
        );
        assert_eq!(
            upgrade_hint(
                Vendor::Codex,
                Path::new("/opt/homebrew/Caskroom/codex/0.120.0/codex"),
                home
            ),
            Some("brew upgrade --cask codex")
        );
        assert_eq!(
            upgrade_hint(
                Vendor::Codex,
                Path::new("/opt/homebrew/Caskroom/codex-fork/0.120.0/codex"),
                home
            ),
            None
        );
    }
}

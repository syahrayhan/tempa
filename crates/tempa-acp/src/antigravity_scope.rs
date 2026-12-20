//! Deliberately fail closed until a shipped Antigravity release has a reviewed
//! contract for isolated OAuth in both login and ACP. Version strings,
//! undocumented flags, and the presence of a token cannot establish that.

use std::fs::{File, symlink_metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::auth::{AGY_ALTERNATE_AUTH_VARS, AGY_APP_DATA, AGY_PROFILE_SETTINGS, CliCommand};
use crate::launch::AgentLaunch;
use crate::resolve_program;

pub(crate) const LEGACY_MARKER: &str = ".tempa-local-login-completed";
pub(crate) const RECEIPT: &str = ".tempa-scoped-login-v1";
const MAX_RECEIPT_BYTES: u64 = 8192;
pub const ISOLATION_UNAVAILABLE: &str =
    "This Antigravity CLI has no verified support for isolated Tempa accounts.";
pub const ISOLATION_REAUTH_REQUIRED: &str =
    "Antigravity’s executable or profile changed. Sign in again to verify this profile.";
const CONFIG_UNVERIFIED: &str = "The Antigravity profile configuration is not verified.";

pub(crate) const STORAGE_ENV: [(&str, &str); 3] = [
    ("AGY_ACP_FORCE_FILE_STORAGE", "1"),
    ("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1"),
    ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
];
const TOKEN_FILES: [&str; 2] = ["acp_token.json", "antigravity-oauth-token"];

/// Each entry needs an independently reviewed release artifact and vendor
/// support for the exact command/environment in this module. An empty list is
/// deliberate: the vendor ACP guide documents shared cached credentials, but
/// not this file-storage contract. An executable cannot self-attest with help,
/// a version string, a config file, or by emitting a token.
const RELEASES: &[Release] = &[];

#[derive(Clone, Copy)]
struct Release {
    os: &'static str,
    arch: &'static str,
    version: &'static str,
    len: u64,
    sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    // Bump when the scope-bearing command or profile configuration changes.
    contract: u32,
    canonical_executable: PathBuf,
    release_version: String,
    sha256: [u8; 32],
    canonical_profile: PathBuf,
}

fn approved_runtime(cli: &Path, releases: &[Release]) -> Option<(PathBuf, Release)> {
    if releases.is_empty() || !cli.is_absolute() {
        return None;
    }
    let canonical = cli.canonicalize().ok()?;
    let meta = symlink_metadata(&canonical).ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    let maybe = releases.iter().filter(|r| {
        r.os == std::env::consts::OS && r.arch == std::env::consts::ARCH && r.len == len
    });
    let candidates: Vec<_> = maybe.collect();
    if candidates.is_empty() {
        return None;
    }
    // Bounded to the published executable size, even if a local file changes
    // during a read. No tokens or vendor account files are opened.
    let mut hash = Sha256::new();
    let mut stream = File::open(&canonical).ok()?.take(len.checked_add(1)?);
    let n = io::copy(&mut stream, &mut hash).ok()?;
    if n != len {
        return None;
    }
    let digest: [u8; 32] = hash.finalize().into();
    Some((canonical, **candidates.iter().find(|r| r.sha256 == digest)?))
}

/// Whether any vendor-supported isolation contracts have been added.
pub const fn antigravity_profile_contracts_available() -> bool {
    !RELEASES.is_empty()
}

/// No process is launched for this check.
pub fn antigravity_profile_supported(cli: &Path) -> bool {
    approved_runtime(cli, RELEASES).is_some()
}

fn receipt_for(cli: &Path, profile: &Path, releases: &[Release]) -> Result<Receipt, &'static str> {
    let (canonical_executable, release) =
        approved_runtime(cli, releases).ok_or(ISOLATION_UNAVAILABLE)?;
    let home = profile.canonicalize().map_err(|_| CONFIG_UNVERIFIED)?;
    let cfg = home.join(AGY_APP_DATA).join("settings.json");
    if home != profile
        || !symlink_metadata(home.join(AGY_APP_DATA)).is_ok_and(|m| m.is_dir())
        || !symlink_metadata(&cfg)
            .is_ok_and(|m| m.is_file() && m.len() == AGY_PROFILE_SETTINGS.len() as u64)
    {
        return Err(CONFIG_UNVERIFIED);
    }
    // Compare only the fixed Tempa-generated, non-secret settings. Other input
    // is not parsed or interpreted as authorization data.
    let mut bytes = Vec::new();
    File::open(cfg)
        .and_then(|file| {
            file.take(AGY_PROFILE_SETTINGS.len() as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| CONFIG_UNVERIFIED)?;
    if bytes != AGY_PROFILE_SETTINGS.as_bytes() {
        return Err(CONFIG_UNVERIFIED);
    }
    Ok(Receipt {
        contract: 1,
        canonical_executable,
        release_version: release.version.into(),
        sha256: release.sha256,
        canonical_profile: home,
    })
}

fn expected_args(profile: &Path, login: bool) -> Vec<String> {
    let mut args = vec![
        "acp".into(),
        "--gemini-dir".into(),
        profile.to_string_lossy().into_owned(),
        "--app-data-dir".into(),
        AGY_APP_DATA.into(),
    ];
    if login {
        args.push("--login".into());
    }
    args
}

fn command_matches(
    profile: &Path,
    login: bool,
    args: &[String],
    env: &[(String, String)],
    env_remove: &[String],
) -> bool {
    args == expected_args(profile, login)
        && env.iter().filter(|(name, _)| name == "GEMINI_HOME").count() == 1
        && env.iter().any(|(name, value)| name == "GEMINI_HOME" && profile.as_os_str() == value.as_str())
        && STORAGE_ENV.iter().all(|(key, value)| {
            env.iter().filter(|(name, _)| name == key).count() == 1
                && env.iter().any(|(k, v)| k == key && v == value)
        })
        && AGY_ALTERNATE_AUTH_VARS.iter().all(|key| {
            !env.iter().any(|(k, _)| k == key) && env_remove.iter().any(|name| name == key)
        })
        // An allowlist, not a search for currently known unsafe flags. These
        // extra variables are set by Tempa's worktree integration/login shell.
        && env.iter().all(|(key, _)| {
            key == "GEMINI_HOME" || key == "PATH"
                || matches!(key.as_str(), "TEMPA_PORT" | "TEMPA_BRANCH" | "TEMPA_ROOT_PATH" | "TEMPA_WORKSPACE_PATH" | "TEMPA_WORKSPACE_NAME")
                || key.strip_prefix("TEMPA_PORT_").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                || STORAGE_ENV.iter().any(|(name, _)| key == name)
        })
}

pub(crate) fn scoped_login_command(
    profile: &Path,
    mut command: CliCommand,
) -> Result<CliCommand, &'static str> {
    let receipt = receipt_for(&command.program, profile, RELEASES)?;
    if !command_matches(
        profile,
        true,
        &command.args,
        &command.env,
        &command.env_remove,
    ) {
        return Err(CONFIG_UNVERIFIED);
    }
    command.program = receipt.canonical_executable;
    Ok(command)
}

/// Returns the exact canonical executable only for a locked named profile
/// whose recorded successful login matches today's approved runtime/config.
pub fn verified_antigravity_launch(
    profile: &Path,
    launch: &AgentLaunch,
) -> Result<PathBuf, &'static str> {
    if RELEASES.is_empty() {
        return Err(ISOLATION_UNAVAILABLE);
    }
    if !command_matches(
        profile,
        false,
        &launch.args,
        &launch.env,
        &launch.env_remove,
    ) {
        return Err(CONFIG_UNVERIFIED);
    }
    let cli = resolve_program(&launch.program).ok_or(ISOLATION_UNAVAILABLE)?;
    verified_receipt(&cli, profile, RELEASES).map(|receipt| receipt.canonical_executable)
}

fn verified_receipt(
    cli: &Path,
    profile: &Path,
    releases: &[Release],
) -> Result<Receipt, &'static str> {
    let current = receipt_for(cli, profile, releases)?;
    if !token_stamps(profile).iter().any(Option::is_some) {
        return Err(ISOLATION_REAUTH_REQUIRED);
    }
    let marker = profile.join(RECEIPT);
    if !symlink_metadata(&marker).is_ok_and(|m| m.is_file() && m.len() <= MAX_RECEIPT_BYTES) {
        return Err(ISOLATION_REAUTH_REQUIRED);
    }
    let file = File::open(marker).map_err(|_| ISOLATION_REAUTH_REQUIRED)?;
    let old: Receipt = serde_json::from_reader(file.take(MAX_RECEIPT_BYTES))
        .map_err(|_| ISOLATION_REAUTH_REQUIRED)?;
    if current != old {
        return Err(ISOLATION_REAUTH_REQUIRED);
    }
    Ok(current)
}

pub(crate) fn scoped_status(cli: &Path, profile: &Path) -> Result<(), &'static str> {
    verified_receipt(cli, profile, RELEASES).map(|_| ())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TokenStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

type TokenStamps = [Option<TokenStamp>; TOKEN_FILES.len()];

/// Metadata only. Never open, copy or hash authentication artifacts.
fn token_stamps(profile: &Path) -> TokenStamps {
    let app = profile.join(AGY_APP_DATA);
    if !symlink_metadata(profile).is_ok_and(|m| m.is_dir())
        || !symlink_metadata(&app).is_ok_and(|m| m.is_dir())
    {
        return [None; TOKEN_FILES.len()];
    }
    TOKEN_FILES.map(|name| {
        let meta = symlink_metadata(app.join(name)).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt as _;
            if meta.nlink() != 1 {
                return None;
            }
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        };
        Some(TokenStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            identity,
        })
    })
}

/// Evidence captured only for an approved official scoped invocation.
pub struct AntigravityLoginAttempt {
    expected: Receipt,
    before: TokenStamps,
}

impl AntigravityLoginAttempt {
    pub fn begin(profile: &Path, command: &CliCommand) -> Option<Self> {
        if !command_matches(
            profile,
            true,
            &command.args,
            &command.env,
            &command.env_remove,
        ) {
            return None;
        }
        Self::capture(&command.program, profile, RELEASES)
    }

    fn capture(cli: &Path, profile: &Path, releases: &[Release]) -> Option<Self> {
        let expected = receipt_for(cli, profile, releases).ok()?;
        Some(Self {
            expected,
            before: token_stamps(profile),
        })
    }

    /// Call only after a non-cancelled successful official CLI exit.
    pub fn record_success(&self) -> io::Result<bool> {
        self.record_with(RELEASES)
    }

    fn record_with(&self, releases: &[Release]) -> io::Result<bool> {
        let p = &self.expected.canonical_profile;
        if receipt_for(&self.expected.canonical_executable, p, releases)
            .ok()
            .as_ref()
            != Some(&self.expected)
            || !token_stamps(p)
                .into_iter()
                .zip(self.before)
                .any(|(after, before)| after.is_some() && after != before)
        {
            return Ok(false);
        }
        let mut output = tempfile::NamedTempFile::new_in(p)?;
        serde_json::to_writer(&mut output, &self.expected).map_err(io::Error::other)?;
        output.flush()?;
        output.persist(p.join(RECEIPT)).map_err(|e| e.error)?;
        Ok(true)
    }
}

pub(crate) fn erase_scoped_login(profile: &Path) -> io::Result<()> {
    for path in TOKEN_FILES
        .into_iter()
        .map(|name| profile.join(AGY_APP_DATA).join(name))
        .chain([profile.join(LEGACY_MARKER), profile.join(RECEIPT)])
    {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_release(code: &[u8], version: &'static str) -> Release {
        Release {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            version,
            len: code.len() as u64,
            sha256: Sha256::digest(code).into(),
        }
    }

    #[test]
    fn receipt_is_invalidated_by_runtime_update_path_or_config_and_never_trusts_token_alone() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        let a = dir.join("profile-a");
        let b = dir.join("profile-b");
        let old = b"synthetic runtime v1";
        let new = b"synthetic runtime v2"; // same length, so check actual bytes
        let cli = dir.join("fixture-agy");
        let override_cli = dir.join("elsewhere");
        let releases = [
            fixture_release(old, "fixture-1"),
            fixture_release(new, "fixture-2"),
        ];
        for profile in [&a, &b] {
            crate::auth::prepare_profile(
                "antigravity",
                profile,
                crate::auth::AuthMode::OfficialCli,
            )
            .unwrap();
            std::fs::write(profile.join(LEGACY_MARKER), "").unwrap();
        }
        let token = a.join(AGY_APP_DATA).join(TOKEN_FILES[0]);
        std::fs::write(&cli, old).unwrap();
        std::fs::write(&override_cli, old).unwrap();
        std::fs::write(&token, b"abandoned fixture").unwrap();
        assert_eq!(
            verified_receipt(&cli, &a, &releases),
            Err(ISOLATION_REAUTH_REQUIRED)
        );
        let attempt = AntigravityLoginAttempt::capture(&cli, &a, &releases).unwrap();
        assert!(!attempt.record_with(&releases).unwrap());
        std::fs::write(&token, b"local fixture freshly written by fictional login").unwrap();
        assert!(attempt.record_with(&releases).unwrap());
        assert!(verified_receipt(&cli, &a, &releases).is_ok());
        assert_eq!(
            verified_receipt(&override_cli, &a, &releases),
            Err(ISOLATION_REAUTH_REQUIRED)
        );
        std::fs::copy(a.join(RECEIPT), b.join(RECEIPT)).unwrap();
        std::fs::write(
            b.join(AGY_APP_DATA).join(TOKEN_FILES[0]),
            b"separate fixture",
        )
        .unwrap();
        assert_eq!(
            verified_receipt(&cli, &b, &releases),
            Err(ISOLATION_REAUTH_REQUIRED)
        );
        std::fs::write(&cli, new).unwrap();
        assert_eq!(
            verified_receipt(&cli, &a, &releases),
            Err(ISOLATION_REAUTH_REQUIRED)
        );
        assert!(
            !attempt.record_with(&releases).unwrap(),
            "old attempt is not recorded after update"
        );
        assert_eq!(scoped_status(&cli, &a), Err(ISOLATION_UNAVAILABLE));
        std::fs::write(&cli, old).unwrap();
        std::fs::write(
            a.join(AGY_APP_DATA).join("settings.json"),
            b"unreviewed configuration",
        )
        .unwrap();
        assert_eq!(
            verified_receipt(&cli, &a, &releases),
            Err(CONFIG_UNVERIFIED)
        );
    }

    #[test]
    fn missing_storage_flag_or_extra_config_arg_is_not_the_reviewed_command() {
        let profile = Path::new("/fixture/profile");
        let mut env: Vec<(String, String)> = STORAGE_ENV
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        env.push(("GEMINI_HOME".into(), profile.to_string_lossy().into_owned()));
        let env_remove = AGY_ALTERNATE_AUTH_VARS.map(str::to_owned);
        let mut args = expected_args(profile, false);
        assert!(command_matches(profile, false, &args, &env, &env_remove));
        args.push("--extra-config".into());
        assert!(!command_matches(profile, false, &args, &env, &env_remove));
        args.pop();
        env.retain(|(key, _)| key != "AGY_CLI_FORCE_FILE_TOKEN_STORAGE");
        assert!(!command_matches(profile, false, &args, &env, &env_remove));
    }
}

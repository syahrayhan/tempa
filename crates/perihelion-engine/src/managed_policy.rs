//! Managed policy: a file an administrator writes to set defaults, lock
//! settings and cap what every user of this Mac may do, as T3 Code's does.
//!
//! Who can change it: only the owner the loader expects (root), because the
//! file and its folder must be theirs and writable by nobody else. Everyone can
//! read it, so it holds no secret. It is read once, when the engine opens. A
//! file that is there but cannot be trusted, read or understood stops the app:
//! nothing is ever loosened by a bad policy. What it does not stop: an
//! administrator, a changed copy of the app, or an agent's own config files.
//!
//! The user's saved settings are not rewritten: the policy is laid over them
//! when they are read, so taking it away gives them back.
//!
//! ```json
//! {
//!   "schemaVersion": 1,
//!   "organization": "Example Corp",
//!   "supportUrl": "https://it.example.com",
//!   "settings": { "agent_browser_access": { "value": false, "locked": true } },
//!   "limits": {
//!     "maxRuntimeMode": "auto-accept-edits",
//!     "providers": { "allowedDrivers": ["claudeAgent", "codex"] },
//!     "browserCookieImport": false,
//!     "mcpGateway": false,
//!     "worktreeLayoutCommands": false,
//!     "updates": { "mode": "off", "allowNightly": false }
//!   }
//! }
//! ```

mod native;
mod remote;
mod tool;

pub use tool::{POLICY_SAMPLE, manageable_settings, policy_check, policy_profile, sign_policy};

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::cleanup::{CleanupRules, ProjectCleanup};
use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::permission_rules::{PermissionRule, RuleAction, parse_permission_rules};
use crate::project_defaults::ProjectDefaults;
use crate::settings::{AppSettings, RuntimeMode, UpdateTrack};

#[cfg(target_os = "macos")]
pub const POLICY_PATH: &str = "/Library/Application Support/Perihelion/policy.json";
#[cfg(not(target_os = "macos"))]
pub const POLICY_PATH: &str = "/etc/perihelion/policy.json";

const MAX_BYTES: u64 = 256 * 1024;
/// Which defaults of the policy the user has since changed.
const USER_SET_KEY: &str = "managed_policy_user_set";
/// What a project may answer for itself, with the settings that answer stands
/// in for: a lock on one of them takes the project's away. Every field of
/// [`ProjectDefaults`] is named here, which a test holds to.
const PROJECT_OVERRIDES: [(&str, &[&str]); 15] = [
    ("chat", &["default_provider_id", "default_model_id"]),
    ("shell", &["terminal_shell"]),
    ("runtime_mode", &["runtime_mode"]),
    ("review_guide_instructions", &["review_guide_instructions"]),
    ("agent_browser_access", &["agent_browser_access"]),
    ("new_worktree", &["new_thread_worktree"]),
    ("submodules", &["worktree_submodules"]),
    ("start_from_remote", &["start_worktree_from_remote"]),
    ("cleanup", &["cleanup"]),
    ("auto_pull", &["auto_pull"]),
    ("merge_method", &["merge_method"]),
    // Only ever turns more agents off.
    ("disabled_providers", &[]),
    // MCP servers can't be managed; `limits` can stop the gateway.
    ("mcp_enabled", &[]),
    ("disabled_skills", &["disabled_skills"]),
    // Commands the user wrote, as their MCP servers are: not managed.
    ("actions", &[]),
];
/// The rules of a project's own cleanup.
const CLEANUP_RULES: [&str; 6] = [
    "worktree_on_delete",
    "worktree_on_merge",
    "worktree_after_days",
    "worktree_settled_after_days",
    "worktree_unchanged",
    "keep_when",
];

fn locks_rule(policy: &ManagedPolicy, rule: &str) -> bool {
    policy.locks(&format!("cleanup.{rule}"))
}

/// Kept by their own methods, with secrets, or in a file of their own, as the
/// shortcuts are, so no policy value could be laid over them.
const NOT_MANAGEABLE: [&str; 9] = [
    "keybindings",
    "bitbucket",
    "mcp_servers",
    "provider_env",
    "text_generators",
    "github_tokens",
    "github_logins",
    "secret_provider",
    "otlp",
];

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManagedPolicy {
    schema_version: u32,
    organization: String,
    #[serde(default)]
    support_url: Option<String>,
    /// By the dotted path of a setting.
    #[serde(default)]
    settings: BTreeMap<String, Managed>,
    #[serde(default)]
    limits: Limits,
    /// Replaces this document with the one it points at.
    #[serde(default)]
    remote: Option<remote::Remote>,
    /// As it was written, to sign and to show.
    #[serde(skip)]
    document: Value,
    /// Where it was read from.
    #[serde(skip)]
    source: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Managed {
    value: Value,
    locked: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Limits {
    max_runtime_mode: Option<RuntimeMode>,
    providers: Option<Providers>,
    browser_cookie_import: Option<bool>,
    mcp_gateway: Option<bool>,
    worktree_layout_commands: Option<bool>,
    updates: Option<Updates>,
    // T3 Code's limits on things Perihelion does not have: accepted, so that one
    // policy can serve both, since there is nothing to turn off.
    #[serde(rename = "telemetry")]
    _telemetry: Option<bool>,
    #[serde(rename = "connect")]
    _connect: Option<bool>,
    #[serde(rename = "webhookTasks")]
    _webhook_tasks: Option<bool>,
    #[serde(rename = "previewTunnel")]
    _preview_tunnel: Option<bool>,
    #[serde(rename = "linkedEnvironments")]
    _linked_environments: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Providers {
    allowed_drivers: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Updates {
    mode: Option<UpdateMode>,
    allow_nightly: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum UpdateMode {
    Auto,
    Off,
}

fn at<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |value, key| value.get(key))
}

fn put(value: &mut Value, path: &str, new: Value) {
    let (parent, key) = match path.rsplit_once('.') {
        Some((parent, key)) => (
            parent
                .split('.')
                .try_fold(value, |value, key| value.get_mut(key)),
            key,
        ),
        None => (Some(value), path),
    };
    if let Some(Value::Object(map)) = parent {
        map.insert(key.to_owned(), new);
    }
}

/// Whether everything `wanted` says is in `got`.
fn holds(got: &Value, wanted: &Value) -> bool {
    match wanted {
        Value::Object(map) => map
            .iter()
            .all(|(key, wanted)| got.get(key).is_some_and(|got| holds(got, wanted))),
        wanted => got == wanted,
    }
}

/// Gives `into` the `fields` of `from`.
pub(crate) fn copy_fields(into: &mut ProjectDefaults, from: &ProjectDefaults, fields: &[&str]) {
    let (Ok(mut value), Ok(from)) = (serde_json::to_value(&*into), serde_json::to_value(from))
    else {
        return;
    };
    for field in fields {
        value[*field] = from[*field].clone();
    }
    // Following Settings for everything is the safe answer to what can't be read.
    *into = serde_json::from_value(value).unwrap_or_default();
}

/// The agent T3 Code's `driver` stands for, as the app calls it.
fn driver_name(driver: &str) -> &str {
    match driver {
        "claudeAgent" | "claude-code" => "Claude",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "cursor" => "Cursor",
        "fx" => "FX",
        "gemini" => "Gemini",
        "kiro" => "Kiro",
        "muse" => "Muse Code",
        "opencode" => "OpenCode",
        "pi" => "Pi",
        "acpRegistry" => "agents you add",
        other => other,
    }
}

fn refused(path: &Path, why: &str) -> Error {
    Error::Invalid(format!(
        "The managed policy at {} {why}. Ask your administrator to fix or remove it.",
        path.display()
    ))
}

/// Whether there is a file at `path` that `owner` alone may write, in a folder
/// of the same kind. `Err`: something is there that can't be trusted.
fn trusted_file(path: &Path, owner: u32) -> std::result::Result<bool, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("can't be read ({error})")),
    };
    let folder = path
        .parent()
        .map(std::fs::symlink_metadata)
        .and_then(std::result::Result::ok);
    let trusted = |meta: &std::fs::Metadata| meta.uid() == owner && meta.mode() & 0o022 == 0;
    if !meta.is_file() || !trusted(&meta) || !folder.is_some_and(|f| f.is_dir() && trusted(&f)) {
        return Err("is not a file only an administrator can write".into());
    }
    Ok(true)
}

fn read_file(path: &Path, owner: u32) -> Result<Option<ManagedPolicy>> {
    if !trusted_file(path, owner).map_err(|why| refused(path, &why))? {
        return Ok(None);
    }
    let mut text = String::new();
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .and_then(|file| file.take(MAX_BYTES).read_to_string(&mut text))
        .map_err(|error| refused(path, &format!("can't be read ({error})")))?;
    let mut policy = ManagedPolicy::parse(&text).map_err(|why| refused(path, &why))?;
    policy.source = path.display().to_string();
    Ok(Some(policy))
}

/// `found`, or the published policy it points at. Without that one this fails,
/// unless the pointer says it is not required and this is the installed one
/// (`saved`): then the pointer applies, which restricts nothing.
fn resolve(
    found: ManagedPolicy,
    path: &Path,
    saved: Option<&Path>,
    saved_first: bool,
    fetch: &dyn Fn(&str) -> std::result::Result<String, String>,
) -> Result<ManagedPolicy> {
    let Some(pointer) = found.remote.clone() else {
        return Ok(found);
    };
    let parse = |text: &str| {
        let policy = ManagedPolicy::parse(text)?;
        match policy.remote {
            Some(_) => Err("a remote policy cannot point at another one".to_owned()),
            None => Ok(policy),
        }
    };
    let url = remote::shown(pointer.url());
    match remote::published(&pointer, saved, saved_first, fetch, &parse) {
        Ok(mut policy) => {
            policy.source = url;
            Ok(policy)
        }
        Err(why) if !pointer.required() && saved.is_some() => {
            log::warn!("no managed policy restrictions apply; {url} is unusable: {why}");
            Ok(found)
        }
        Err(why) => Err(refused(
            path,
            &format!("points at {url}, which can't be used: {why}"),
        )),
    }
}

impl ManagedPolicy {
    /// The policy at `path`, which `owner` alone may write; none when there is
    /// no file. Anything wrong with a file that is there is an error. A pointer
    /// to a published policy is downloaded, with nothing saved or fallen back on.
    pub fn load(path: &Path, owner: u32) -> Result<Option<Self>> {
        let found = read_file(path, owner)?;
        found
            .map(|policy| resolve(policy, path, None, false, &remote::download))
            .transpose()
    }

    /// This machine's policy: [`POLICY_PATH`], or on macOS what a device profile
    /// set for the app. Both at once is refused. The copy of a published policy
    /// is kept in `data_dir`.
    pub fn installed(data_dir: &Path) -> Result<Option<Self>> {
        Self::installed_from(data_dir, false)
    }

    /// `saved_first`: see [`remote::published`].
    fn installed_from(data_dir: &Path, saved_first: bool) -> Result<Option<Self>> {
        let file = read_file(Path::new(POLICY_PATH), 0)?;
        let profile = Path::new(native::PROFILE_PATH);
        let set = if cfg!(target_os = "macos") {
            native::read(profile, 0).map_err(|why| refused(profile, &why))?
        } else {
            None
        };
        let (policy, path) = match (file, set) {
            (Some(_), Some(_)) => {
                return Err(refused(
                    profile,
                    "is set by a configuration profile and by a policy file",
                ));
            }
            (Some(policy), None) => (policy, Path::new(POLICY_PATH)),
            (None, Some(text)) => {
                let mut policy = Self::parse(&text).map_err(|why| refused(profile, &why))?;
                policy.source = native::PROFILE_PATH.to_owned();
                (policy, profile)
            }
            (None, None) => return Ok(None),
        };
        let saved = data_dir.join(remote::SAVED_NAME);
        resolve(policy, path, Some(&saved), saved_first, &remote::download).map(Some)
    }

    fn parse(text: &str) -> std::result::Result<Self, String> {
        let invalid = |error: serde_json::Error| format!("is not valid ({error})");
        let document: Value = serde_json::from_str(text).map_err(invalid)?;
        let mut policy: Self = serde_json::from_str(text).map_err(invalid)?;
        if policy.schema_version != 1 {
            return Err("has a schemaVersion this version does not know".into());
        }
        if policy.organization.trim().is_empty() {
            return Err("names no organization".into());
        }
        if let Some(url) = &policy.support_url
            && !url.split_once("://").is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
            })
        {
            return Err("has a supportUrl that is not a web address".into());
        }
        if let Some(remote) = &policy.remote {
            if document.get("settings").is_some() || document.get("limits").is_some() {
                return Err("has settings or limits beside its remote".into());
            }
            remote.check()?;
        }
        let defaults = serde_json::to_value(AppSettings::default()).map_err(|e| e.to_string())?;
        for (setting, managed) in &policy.settings {
            let first = setting.split('.').next().unwrap_or_default();
            if NOT_MANAGEABLE.contains(&first) || at(&defaults, setting).is_none() {
                return Err(format!("manages {setting}, which can't be managed"));
            }
            // Some settings fall back to their default on a value they can't
            // read, which would quietly ignore the policy.
            let mut with = defaults.clone();
            put(&mut with, setting, managed.value.clone());
            let read = serde_json::from_value::<AppSettings>(with)
                .and_then(serde_json::to_value)
                .ok();
            if !read.is_some_and(|read| {
                at(&read, setting).is_some_and(|got| holds(got, &managed.value))
            }) {
                return Err(format!("has a value {setting} can't take"));
            }
        }
        policy.document = document;
        Ok(policy)
    }

    /// Where it was read from: a file, a profile or an address.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Tells two policies apart, as `policy show` needs.
    pub fn fingerprint(&self) -> String {
        let mut digest = crate::sha256::hex(self.document.to_string().as_bytes());
        digest.truncate(12);
        digest
    }

    pub fn organization(&self) -> &str {
        self.organization.trim()
    }

    pub fn support_url(&self) -> Option<&str> {
        self.support_url.as_deref()
    }

    /// What the policy limits and fixes, for Settings.
    pub fn in_words(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let cap = self.max_runtime_mode();
        if cap < RuntimeMode::FullAccess {
            lines.push(format!(
                "Chats run in {} at most. Rules that allow, and your own binary paths, \
                 arguments and environment variables for agents, are not used.",
                cap.label()
            ));
        }
        if let Some(allowed) = self
            .limits
            .providers
            .as_ref()
            .and_then(|p| p.allowed_drivers.as_ref())
        {
            let names: Vec<&str> = allowed.iter().map(|driver| driver_name(driver)).collect();
            lines.push(format!("Agents allowed: {}.", names.join(", ")));
        }
        for (off, what) in [
            (!self.allows_cookie_import(), "Importing browser cookies"),
            (!self.allows_mcp_gateway(), "The MCP gateway"),
            (
                !self.allows_layout_commands(),
                "Projects\u{2019} worktree commands",
            ),
            (self.updates_off(), "App updates"),
            (self.no_nightly(), "Nightly builds"),
        ] {
            if off {
                lines.push(format!("{what}: off."));
            }
        }
        let locked: Vec<String> = self
            .settings
            .iter()
            .filter(|(_, m)| m.locked)
            .map(|(path, _)| path.replace(['_', '.'], " "))
            .collect();
        if !locked.is_empty() {
            lines.push(format!("Fixed settings: {}.", locked.join(", ")));
        }
        lines
    }

    /// The loosest permission mode any chat may run in.
    pub fn max_runtime_mode(&self) -> RuntimeMode {
        self.limits
            .max_runtime_mode
            .unwrap_or(RuntimeMode::FullAccess)
    }

    /// Whether `provider` may be started. The names are T3 Code's drivers;
    /// every agent the user added is `acpRegistry`.
    pub fn allows_provider(&self, provider: &str) -> bool {
        let Some(allowed) = self
            .limits
            .providers
            .as_ref()
            .and_then(|p| p.allowed_drivers.as_ref())
        else {
            return true;
        };
        let driver = match provider {
            // Perihelion's own stand-in, which runs nothing.
            "demo" => return true,
            "claude-code" => "claudeAgent",
            "antigravity" | "codex" | "cursor" | "fx" | "gemini" | "kiro" | "muse" | "opencode"
            | "pi" => provider,
            _ => "acpRegistry",
        };
        allowed
            .iter()
            .any(|name| name == driver || name == provider)
    }

    pub fn allows_cookie_import(&self) -> bool {
        self.limits.browser_cookie_import != Some(false)
    }

    pub(crate) fn allows_mcp_gateway(&self) -> bool {
        self.limits.mcp_gateway != Some(false)
    }

    pub(crate) fn allows_layout_commands(&self) -> bool {
        self.limits.worktree_layout_commands != Some(false)
    }

    fn updates_off(&self) -> bool {
        self.limits
            .updates
            .as_ref()
            .is_some_and(|u| u.mode == Some(UpdateMode::Off))
    }

    fn no_nightly(&self) -> bool {
        self.limits
            .updates
            .as_ref()
            .is_some_and(|u| u.allow_nightly == Some(false))
    }

    /// Whether the policy fixes the setting at `path`, or a part of it.
    pub fn locks(&self, path: &str) -> bool {
        let within = |inner: &str, outer: &str| {
            inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        self.locked_paths()
            .any(|locked| within(path, locked) || within(locked, path))
    }

    /// The paths the policy fixes.
    fn locked_paths(&self) -> impl Iterator<Item = &str> {
        self.settings
            .iter()
            .filter(|(_, m)| m.locked)
            .map(|(path, _)| path.as_str())
            .chain(self.updates_off().then_some("check_app_updates"))
    }

    /// The settings the policy has a say in, and whether each is fixed.
    fn governed(&self) -> BTreeMap<&str, bool> {
        let mut out: BTreeMap<&str, bool> = self
            .settings
            .iter()
            .map(|(path, m)| (path.as_str(), m.locked))
            .collect();
        if self.limits.max_runtime_mode.is_some() {
            out.entry("runtime_mode").or_insert(false);
        }
        if self.updates_off() {
            out.insert("check_app_updates", true);
        }
        if self.no_nightly() {
            out.entry("update_track").or_insert(false);
        }
        out
    }

    /// `stored` as the app is to see it.
    fn over(&self, stored: &AppSettings, user_set: &BTreeSet<String>) -> AppSettings {
        let (Ok(mut value), Ok(defaults)) = (
            serde_json::to_value(stored),
            serde_json::to_value(AppSettings::default()),
        ) else {
            return stored.clone();
        };
        for (path, managed) in &self.settings {
            let untouched = !user_set.contains(path) && at(&value, path) == at(&defaults, path);
            if managed.locked || untouched {
                put(&mut value, path, managed.value.clone());
            }
        }
        let mut out: AppSettings = serde_json::from_value(value).unwrap_or_else(|_| stored.clone());
        out.runtime_mode = out.runtime_mode.min(self.max_runtime_mode());
        if self.updates_off() {
            out.check_app_updates = false;
        }
        if self.no_nightly() && out.update_track != Some(UpdateTrack::Stable) {
            out.update_track = Some(UpdateTrack::Stable);
        }
        out.managed_launch = self.max_runtime_mode() < RuntimeMode::FullAccess;
        out
    }

    /// What to save for `incoming`, which was read through the policy: the
    /// user's own value stays where they could not or did not change it.
    fn under(
        &self,
        incoming: &AppSettings,
        stored: &AppSettings,
        user_set: &mut BTreeSet<String>,
    ) -> AppSettings {
        let shown = self.over(stored, user_set);
        let (Ok(mut value), Ok(stored), Ok(shown)) = (
            serde_json::to_value(incoming),
            serde_json::to_value(stored),
            serde_json::to_value(shown),
        ) else {
            return incoming.clone();
        };
        for (path, locked) in self.governed() {
            if locked || at(&value, path) == at(&shown, path) {
                let own = at(&stored, path).cloned().unwrap_or(Value::Null);
                put(&mut value, path, own);
            } else {
                user_set.insert(path.to_owned());
            }
        }
        serde_json::from_value(value).unwrap_or_else(|_| incoming.clone())
    }
}

impl Engine {
    /// Reads the policy at `path`, which `owner` alone may write. The first one
    /// loaded stays until the app is opened again.
    pub fn load_managed_policy(&self, path: &Path, owner: u32) -> Result<()> {
        if let Some(policy) = ManagedPolicy::load(path, owner)? {
            let _ = self.inner.policy.set(policy);
        }
        Ok(())
    }

    /// [`ManagedPolicy::installed`], kept until the app is opened again.
    pub(crate) fn load_installed_policy(&self, helper: bool) -> Result<()> {
        if let Some(policy) = ManagedPolicy::installed_from(self.data_dir(), helper)? {
            let _ = self.inner.policy.set(policy);
        }
        Ok(())
    }

    /// Which policy this run holds; nulls without one.
    pub(crate) fn loaded_policy(&self) -> Value {
        let policy = self.managed_policy();
        serde_json::json!({
            "fingerprint": policy.map(ManagedPolicy::fingerprint),
            "organization": policy.map(ManagedPolicy::organization),
            "source": policy.map(ManagedPolicy::source),
        })
    }

    pub fn managed_policy(&self) -> Option<&ManagedPolicy> {
        self.inner.policy.get()
    }

    fn policy_user_set(&self) -> BTreeSet<String> {
        self.store()
            .get_setting(USER_SET_KEY)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// The settings as the app is to see them.
    pub(crate) fn apply_policy(&self, stored: AppSettings) -> AppSettings {
        match self.managed_policy() {
            Some(policy) => policy.over(&stored, &self.policy_user_set()),
            None => stored,
        }
    }

    /// The settings to save for `incoming`.
    pub(crate) fn keep_under_policy(
        &self,
        incoming: &AppSettings,
        stored: &AppSettings,
    ) -> Result<AppSettings> {
        let Some(policy) = self.managed_policy() else {
            return Ok(incoming.clone());
        };
        let mut user_set = self.policy_user_set();
        let out = policy.under(incoming, stored, &mut user_set);
        let json = serde_json::to_string(&user_set)
            .map_err(|e| Error::Invalid(format!("saving settings: {e}")))?;
        self.store().set_setting(USER_SET_KEY, &json)?;
        Ok(out)
    }

    /// `mode`, or the policy's cap when `mode` is looser.
    pub(crate) fn cap_runtime_mode(&self, mode: RuntimeMode) -> RuntimeMode {
        self.managed_policy()
            .map_or(mode, |p| mode.min(p.max_runtime_mode()))
    }

    /// Whether permission modes are capped, so that no rule may allow more.
    pub fn policy_caps_modes(&self) -> bool {
        self.managed_policy()
            .is_some_and(|p| p.max_runtime_mode() < RuntimeMode::FullAccess)
    }

    /// Why the policy keeps `what` from happening.
    pub(crate) fn refused_by_policy(&self, what: &str) -> Error {
        let organization = self
            .managed_policy()
            .map_or("Your administrator", ManagedPolicy::organization);
        Error::Invalid(format!("{organization}'s policy does not allow {what}."))
    }

    /// The rules of `text` that hold: under a cap on permission modes, only
    /// those that refuse, since an allow rule would approve past the cap.
    pub fn permission_rules(&self, text: &str) -> Vec<PermissionRule> {
        let (mut rules, _) = parse_permission_rules(text);
        if self.policy_caps_modes() {
            rules.retain(|rule| rule.action != RuleAction::Allow);
        }
        rules
    }

    /// Whether going from `before` to `after` changes a setting the policy
    /// locks.
    pub fn policy_locks_change(&self, before: &AppSettings, after: &AppSettings) -> bool {
        let Some(policy) = self.managed_policy() else {
            return false;
        };
        let (Ok(before), Ok(after)) = (serde_json::to_value(before), serde_json::to_value(after))
        else {
            return false;
        };
        policy
            .locked_paths()
            .any(|path| at(&before, path) != at(&after, path))
    }

    pub fn policy_allows_provider(&self, provider: &str) -> bool {
        self.managed_policy()
            .is_none_or(|p| p.allows_provider(provider))
    }

    /// Marks the agents the policy refuses as off.
    pub(crate) fn drop_refused_providers(&self, choices: &mut [AgentChoice]) {
        for choice in choices {
            if !self.policy_allows_provider(&choice.provider) {
                choice.enabled = false;
                choice.available = false;
            }
        }
    }

    /// The fields of [`ProjectDefaults`] the policy lets no project answer.
    pub fn locked_overrides(&self) -> Vec<&'static str> {
        let Some(policy) = self.managed_policy() else {
            return Vec::new();
        };
        PROJECT_OVERRIDES
            .iter()
            .filter(|(field, settings)| match *field {
                // One locked rule leaves the others the project's:
                // [`Engine::keep_locked_rules`] holds that one.
                "cleanup" => CLEANUP_RULES.iter().all(|rule| locks_rule(policy, rule)),
                _ => settings.iter().any(|path| policy.locks(path)),
            })
            .map(|(field, _)| *field)
            .collect()
    }

    /// Takes a project's own answers away where the policy locks the setting.
    pub(crate) fn drop_locked_overrides(&self, defaults: &mut ProjectDefaults) {
        let locked = self.locked_overrides();
        if !locked.is_empty() {
            copy_fields(defaults, &ProjectDefaults::default(), &locked);
        }
        if defaults.cleanup.is_some()
            && let Ok(settings) = self.settings()
        {
            self.keep_locked_rules(&mut defaults.cleanup, &settings.cleanup);
        }
    }

    /// Each locked rule of a project's own cleanup is the one in `from`.
    pub(crate) fn keep_locked_rules(
        &self,
        cleanup: &mut Option<ProjectCleanup>,
        from: &CleanupRules,
    ) {
        let (Some(policy), Some(own)) = (self.managed_policy(), *cleanup) else {
            return;
        };
        let before = match own {
            ProjectCleanup::Off => CleanupRules::default(),
            ProjectCleanup::Custom(rules) => rules,
        };
        let (Ok(mut rules), Ok(from)) = (serde_json::to_value(before), serde_json::to_value(from))
        else {
            return;
        };
        for rule in CLEANUP_RULES.iter().filter(|r| locks_rule(policy, r)) {
            rules[*rule] = from[*rule].clone();
        }
        // "Off" stays "Off" unless a locked rule says to remove something.
        if let Ok(rules) = serde_json::from_value::<CleanupRules>(rules)
            && rules != before
        {
            *cleanup = Some(ProjectCleanup::Custom(rules));
        }
    }

    pub fn check_cookie_import(&self) -> Result<()> {
        match self.managed_policy() {
            Some(policy) if !policy.allows_cookie_import() => {
                Err(self.refused_by_policy("importing browser cookies"))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const POLICY: &str = r#"{
        "schemaVersion": 1,
        "organization": "Example Corp",
        "settings": {
            "agent_browser_access": { "value": false, "locked": true },
            "auto_pull": { "value": true, "locked": false }
        },
        "limits": {
            "maxRuntimeMode": "auto-accept-edits",
            "providers": { "allowedDrivers": ["claudeAgent"] },
            "updates": { "mode": "off" },
            "telemetry": false
        }
    }"#;

    fn file(text: &str, mode: u32) -> (tempfile::TempDir, std::path::PathBuf, u32) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        (dir, path, owner)
    }

    #[test]
    fn a_pointer_replaces_the_policy_and_only_it_can_say_it_is_not_required() {
        let pointer = r#"{"schemaVersion": 1, "organization": "Org",
            "remote": {"url": "https://p.example/x", "publicKeys": ["not a key"]}}"#;
        let (_dir, path, owner) = file(pointer, 0o644);
        let found = read_file(&path, owner).unwrap().unwrap();
        let away = |_: &str| Err("away".to_owned());
        let saved = path.with_file_name("saved");
        let error = resolve(found.clone(), &path, Some(&saved), false, &away).unwrap_err();
        assert!(
            error.to_string().contains("points at https://p.example/x"),
            "{error}"
        );

        let optional = pointer.replace("\"publicKeys\"", "\"required\": false, \"publicKeys\"");
        std::fs::write(&path, &optional).unwrap();
        let found = read_file(&path, owner).unwrap().unwrap();
        let open = resolve(found.clone(), &path, Some(&saved), false, &away).unwrap();
        assert!(open.settings.is_empty());
        // A check of a draft still says what is wrong.
        assert!(resolve(found, &path, None, false, &away).is_err());

        for beside in [r#""settings": {},"#, r#""limits": {},"#] {
            let both = pointer.replace("\"remote\"", &format!("{beside} \"remote\""));
            assert!(ManagedPolicy::parse(&both).is_err(), "{beside}");
        }
    }

    #[test]
    fn a_policy_that_cannot_be_trusted_or_understood_is_an_error_not_ignored() {
        let (dir, path, owner) = file(POLICY, 0o644);
        assert!(ManagedPolicy::load(&path, owner).unwrap().is_some());
        assert!(
            ManagedPolicy::load(&dir.path().join("none.json"), owner)
                .unwrap()
                .is_none()
        );
        // Someone else's file, or one others can write.
        assert!(ManagedPolicy::load(&path, owner + 1).is_err());
        let (_dir, open, owner) = file(POLICY, 0o666);
        assert!(ManagedPolicy::load(&open, owner).is_err());
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(ManagedPolicy::load(&link, owner).is_err());

        for bad in [
            "",
            "{",
            r#"{"schemaVersion":2,"organization":"x"}"#,
            r#"{"schemaVersion":1,"organization":""}"#,
            r#"{"schemaVersion":1,"organization":"x","limit":{}}"#,
            r#"{"schemaVersion":1,"organization":"x","limits":{"maxMode":"auto"}}"#,
            r#"{"schemaVersion":1,"organization":"x","limits":{"providers":{"instances":{}}}}"#,
            r#"{"schemaVersion":1,"organization":"x","settings":{"nope":{"value":1,"locked":true}}}"#,
            r#"{"schemaVersion":1,"organization":"x","settings":{"provider_env":{"value":{},"locked":true}}}"#,
            r#"{"schemaVersion":1,"organization":"x","settings":{"runtime_mode":{"value":"all","locked":true}}}"#,
        ] {
            let (_dir, path, owner) = file(bad, 0o644);
            assert!(ManagedPolicy::load(&path, owner).is_err(), "{bad}");
        }
    }

    #[test]
    fn locks_and_limits_hold_and_the_users_own_settings_come_back() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .update_settings(|s| {
                s.runtime_mode = RuntimeMode::FullAccess;
                s.check_app_updates = true;
            })
            .unwrap();
        let (_dir, path, owner) = file(POLICY, 0o644);
        engine.load_managed_policy(&path, owner).unwrap();

        let shown = engine.settings().unwrap();
        assert!(!shown.agent_browser_access && shown.auto_pull && !shown.check_app_updates);
        assert_eq!(shown.runtime_mode, RuntimeMode::AutoAcceptEdits);
        let after = engine
            .update_settings(|s| {
                s.agent_browser_access = true;
                s.check_app_updates = true;
                // A default the user may change.
                s.auto_pull = false;
            })
            .unwrap();
        assert!(!after.agent_browser_access && !after.check_app_updates && !after.auto_pull);
        assert!(engine.policy_caps_modes());
        assert!(engine.check_cookie_import().is_ok());
        assert!(engine.permission_rules("allow execute *").is_empty());
        assert_eq!(engine.permission_rules("deny execute rm *").len(), 1);
        let mut changed = shown.clone();
        changed.agent_browser_access = true;
        assert!(engine.policy_locks_change(&shown, &changed));
        changed = shown.clone();
        changed.auto_pull = false;
        assert!(!engine.policy_locks_change(&shown, &changed));
        let policy = engine.managed_policy().unwrap();
        assert!(policy.allows_provider("claude-code") && !policy.allows_provider("codex"));
        assert!(!policy.allows_provider("my-agent") && policy.allows_provider("demo"));

        // What was saved is the user's own.
        let raw = engine.store().get_setting("app_settings").unwrap().unwrap();
        let saved: AppSettings = serde_json::from_str(&raw).unwrap();
        assert!(saved.agent_browser_access && saved.check_app_updates);
        assert_eq!(saved.runtime_mode, RuntimeMode::FullAccess);
    }

    #[test]
    fn every_value_a_project_can_override_gives_way_to_a_lock() {
        let fields = serde_json::to_value(ProjectDefaults::default()).unwrap();
        let mut named: Vec<&str> = PROJECT_OVERRIDES.iter().map(|(field, _)| *field).collect();
        named.sort_unstable();
        let mut all: Vec<&str> = fields
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        all.sort_unstable();
        assert_eq!(named, all, "decide what a lock does to the new field");

        // A value of each field's own, so that dropping it shows.
        let own: ProjectDefaults = serde_json::from_value(serde_json::json!({
            "chat": { "provider": "codex", "account_id": "a", "model": null },
            "shell": "sh",
            "runtime_mode": "full-access",
            "review_guide_instructions": "mine",
            "agent_browser_access": true,
            "new_worktree": true,
            "submodules": "none",
            "start_from_remote": true,
            "cleanup": "off",
            "auto_pull": true,
            "merge_method": "rebase",
            "disabled_providers": ["codex"],
            "mcp_enabled": { "x": true },
            "disabled_skills": { "x": false },
            "actions": [],
        }))
        .unwrap();
        let settings = serde_json::to_value(AppSettings::default()).unwrap();
        for (field, paths) in PROJECT_OVERRIDES {
            for path in paths {
                let value = at(&settings, path).unwrap_or_else(|| panic!("no setting {path}"));
                let policy = serde_json::json!({
                    "schemaVersion": 1,
                    "organization": "Example Corp",
                    "settings": { *path: { "value": value, "locked": true } },
                });
                let (_dir, file, owner) = file(&policy.to_string(), 0o644);
                let data = tempfile::tempdir().unwrap();
                let engine = Engine::in_memory(data.path()).unwrap();
                engine.load_managed_policy(&file, owner).unwrap();
                let mut left = own.clone();
                engine.drop_locked_overrides(&mut left);
                let left = serde_json::to_value(&left).unwrap();
                assert_eq!(left[field], fields[field], "{field} beat a lock on {path}");
            }
        }
    }

    #[test]
    fn drafts_are_kept_when_the_policy_says_so_against_the_users_own_choice() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "A", crate::Isolation::ProjectRoot)
            .unwrap();
        let policy = r#"{"schemaVersion":1,"organization":"x",
            "settings":{"recover_composer_drafts":{"value":true,"locked":true}}}"#;
        let (_dir, path, owner) = file(policy, 0o644);
        engine.load_managed_policy(&path, owner).unwrap();
        let draft = crate::SavedComposerDraft {
            text: "Unsent".into(),
            ..Default::default()
        };
        engine.save_composer_draft(&chat.id, &draft).unwrap();
        // Another setting saved meanwhile clears nothing.
        engine
            .update_settings(|s| s.auto_pull = !s.auto_pull)
            .unwrap();
        let kept = engine.store().saved_composer_draft(&chat.id).unwrap();
        assert_eq!(kept, Some(draft));
    }

    #[test]
    fn a_locked_default_agent_beats_the_snapshot_a_chat_already_has() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let chat = perihelion_core::ThreadId::generate();
        let snapshot = r#"{"provider":"codex","account_id":"a","model":null}"#;
        let key = format!("new_chat_project_default:{chat}");
        engine.store().set_setting(&key, snapshot).unwrap();
        assert!(engine.new_chat_project_default(&chat).unwrap().is_some());

        let policy = r#"{"schemaVersion":1,"organization":"x",
            "settings":{"default_provider_id":{"value":"claude-code","locked":true}}}"#;
        let (_dir, path, owner) = file(policy, 0o644);
        engine.load_managed_policy(&path, owner).unwrap();
        assert_eq!(engine.new_chat_project_default(&chat).unwrap(), None);
    }

    #[test]
    fn a_projects_cleanup_off_outlives_a_lock() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let off = ProjectDefaults {
            cleanup: Some(crate::ProjectCleanup::Off),
            ..ProjectDefaults::default()
        };
        engine.save_project_defaults(&project.id, &off).unwrap();
        let policy = r#"{"schemaVersion":1,"organization":"x",
            "settings":{"cleanup.worktree_on_merge":{"value":true,"locked":true}}}"#;
        let (_dir, path, owner) = file(policy, 0o644);
        engine.load_managed_policy(&path, owner).unwrap();
        let mut shown = engine.project_defaults(&project.id).unwrap();
        assert_ne!(shown.cleanup, off.cleanup, "the policy removes worktrees");
        // Something else of the project is saved.
        shown.mcp_enabled.insert("docs".into(), false);
        engine.save_project_defaults(&project.id, &shown).unwrap();
        let saved = engine
            .store()
            .get_setting(&format!("project_defaults:{}", project.id));
        assert!(!saved.unwrap().unwrap().contains("worktree_on_merge"));
    }

    #[test]
    fn a_lock_on_one_cleanup_rule_holds_that_rule_alone() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let defaults = ProjectDefaults {
            cleanup: Some(crate::ProjectCleanup::Custom(crate::CleanupRules {
                worktree_on_delete: true,
                worktree_on_merge: true,
                ..crate::CleanupRules::default()
            })),
            ..ProjectDefaults::default()
        };
        engine
            .save_project_defaults(&project.id, &defaults)
            .unwrap();
        assert!(engine.cleanup_enabled());

        let policy = r#"{"schemaVersion":1,"organization":"x",
            "settings":{"cleanup.worktree_on_delete":{"value":false,"locked":true}}}"#;
        let (_dir, path, owner) = file(policy, 0o644);
        engine.load_managed_policy(&path, owner).unwrap();
        let kept = crate::ProjectCleanup::Custom(crate::CleanupRules {
            worktree_on_merge: true,
            ..crate::CleanupRules::default()
        });
        let own = engine.project_defaults(&project.id).unwrap();
        assert_eq!(own.cleanup, Some(kept));
        // Saved again as shown, the locked rule stays as the user left it.
        engine.save_project_defaults(&project.id, &own).unwrap();
        let saved = engine
            .store()
            .get_setting(&format!("project_defaults:{}", project.id));
        assert!(
            saved
                .unwrap()
                .unwrap()
                .contains(r#""worktree_on_delete":true"#)
        );
        // The rest of the rules stay the user's.
        let before = engine.settings().unwrap();
        let mut after = before.clone();
        after.cleanup.logs_after_days = Some(3);
        assert!(!engine.policy_locks_change(&before, &after));
        after.cleanup.worktree_on_delete = true;
        assert!(engine.policy_locks_change(&before, &after));
    }

    #[test]
    fn saving_a_projects_defaults_under_a_policy_keeps_the_locked_ones() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let mine = ProjectDefaults {
            agent_browser_access: Some(true),
            ..ProjectDefaults::default()
        };
        engine.save_project_defaults(&project.id, &mine).unwrap();
        let (_dir, path, owner) = file(POLICY, 0o644);
        engine.load_managed_policy(&path, owner).unwrap();

        let mut shown = engine.project_defaults(&project.id).unwrap();
        assert_eq!(shown.agent_browser_access, None);
        shown.merge_method = Some("rebase".into());
        engine.save_project_defaults(&project.id, &shown).unwrap();

        let key = format!("project_defaults:{}", project.id);
        let raw = engine.store().get_setting(&key).unwrap().unwrap();
        let stored: ProjectDefaults = serde_json::from_str(&raw).unwrap();
        assert_eq!(stored.agent_browser_access, Some(true));
        assert_eq!(stored.merge_method.as_deref(), Some("rebase"));
    }
}

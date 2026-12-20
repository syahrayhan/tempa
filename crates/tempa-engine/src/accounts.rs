//! Tempa-owned provider accounts.
//!
//! For the providers in [`MANAGED_PROVIDERS`] Tempa never uses the account the
//! user signed in to in their terminal. Each Tempa account is a private config
//! home under `data_dir/accounts/<provider>/<account>`, and the vendor CLI is
//! pointed at it through its own variables and flags (see
//! [`tempa_acp::isolate`]). The CLI signs in, stores and refreshes its own
//! credentials there (or, for Claude Code on macOS, in a Keychain item scoped
//! to that directory); Tempa only starts the CLI and never reads them.
//!
//! A provider can have several accounts; one of them is active and every new
//! agent connection of that provider runs on it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tempa_acp::WeakAgentProcess;

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

const ACCOUNTS_KEY: &str = "provider_accounts";
const ACCOUNTS_BACKUP_KEY: &str = "provider_accounts_corrupt_backup";
/// Folder under the data directory that holds every account's config home.
const ACCOUNTS_DIR: &str = "accounts";

/// Providers whose agents only run on Tempa's own accounts.
pub const MANAGED_PROVIDERS: [&str; 2] = ["claude-code", "antigravity"];

/// Providers that support isolated Tempa accounts (either exclusively, for
/// [`MANAGED_PROVIDERS`], or alongside the user's terminal login).
pub const MULTI_ACCOUNT_PROVIDERS: [&str; 8] = [
    "claude-code",
    "antigravity",
    "codex",
    "opencode",
    "kiro",
    "gemini",
    "cursor",
    "pi",
];

/// Whether `provider` runs on Tempa's own accounts instead of the terminal's.
pub fn is_managed_provider(provider: &str) -> bool {
    MANAGED_PROVIDERS.contains(&provider)
}

/// Whether `provider` supports isolated Tempa accounts.
pub fn supports_accounts(provider: &str) -> bool {
    MULTI_ACCOUNT_PROVIDERS.contains(&provider)
}

/// One Tempa account of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccount {
    /// Stable id, unique within the provider; also the folder name.
    pub id: String,
    /// Provider preset id, such as `claude-code`.
    pub provider_id: String,
    /// Name shown in menus.
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ActiveAccount {
    provider_id: String,
    account_id: String,
}

/// Everything stored under [`ACCOUNTS_KEY`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct AccountBook {
    accounts: Vec<ProviderAccount>,
    active: Vec<ActiveAccount>,
}

impl AccountBook {
    fn active_id(&self, provider: &str) -> Option<&str> {
        self.active
            .iter()
            .find(|a| a.provider_id == provider)
            .map(|a| a.account_id.as_str())
            .filter(|id| self.find(provider, id).is_some())
    }

    fn find(&self, provider: &str, id: &str) -> Option<&ProviderAccount> {
        self.accounts
            .iter()
            .find(|a| a.provider_id == provider && a.id == id)
    }

    fn set_active(&mut self, provider: &str, id: Option<&str>) {
        self.active.retain(|a| a.provider_id != provider);
        if let Some(id) = id {
            self.active.push(ActiveAccount {
                provider_id: provider.to_owned(),
                account_id: id.to_owned(),
            });
        }
    }

    /// A reusable display number, separate from the permanent identity.
    fn next_label(&self, provider: &str) -> String {
        (1..)
            .map(|n| format!("Account {n}"))
            .find(|label| {
                !self
                    .accounts
                    .iter()
                    .any(|a| a.provider_id == provider && a.label == *label)
            })
            .expect("an unbounded range always has a free label")
    }
}

/// Ids become folder names, so only plain ones are accepted.
fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn ensure_supports_accounts(provider: &str) -> Result<()> {
    if supports_accounts(provider) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{provider} does not support Tempa accounts"
        )))
    }
}

/// Config home of `account` under `data_dir`.
pub(crate) fn account_dir_in(data_dir: &Path, account: &ProviderAccount) -> Option<PathBuf> {
    (supports_accounts(&account.provider_id) && is_safe_id(&account.id)).then(|| {
        data_dir
            .join(ACCOUNTS_DIR)
            .join(&account.provider_id)
            .join(&account.id)
    })
}

#[derive(Default)]
pub(crate) struct AccountRuntime {
    in_use: usize,
    disconnecting: bool,
    processes: Vec<WeakAgentProcess>,
}

/// Keeps a profile in use for a short operation such as an auth probe, a
/// handshake or turn setup. The persisted running turn takes over afterward.
pub struct ProviderProfileUse {
    engine: Engine,
    key: String,
    exclusive: bool,
}

impl ProviderProfileUse {
    pub(crate) fn track_process(&self, process: WeakAgentProcess) {
        let mut runtime = self
            .engine
            .inner
            .account_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(state) = runtime.get_mut(&self.key) {
            state.processes.retain(WeakAgentProcess::is_running);
            state.processes.push(process);
        }
    }
}

impl Drop for ProviderProfileUse {
    fn drop(&mut self) {
        let mut runtime = self
            .engine
            .inner
            .account_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(state) = runtime.get_mut(&self.key) {
            if self.exclusive {
                state.disconnecting = false;
            } else {
                state.in_use -= 1;
            }
            state.processes.retain(WeakAgentProcess::is_running);
            if state.in_use == 0 && !state.disconnecting && state.processes.is_empty() {
                runtime.remove(&self.key);
            }
        }
    }
}

fn sign_out_blocked() -> Error {
    Error::Invalid(
        "This account is in use. Wait for its active chats and connection checks to finish.".into(),
    )
}

fn isolated_directory(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(std::io::Error::other(
            "the profile path is not a private directory",
        ));
    }
    Ok(())
}

impl Engine {
    fn account_write(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .account_writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn account_book(&self) -> Result<AccountBook> {
        let Some(raw) = self.inner.store.get_setting(ACCOUNTS_KEY)? else {
            return Ok(AccountBook::default());
        };
        match serde_json::from_str::<AccountBook>(&raw) {
            Ok(mut book) => {
                // Never hand out a path built from a tampered entry.
                book.accounts
                    .retain(|a| supports_accounts(&a.provider_id) && is_safe_id(&a.id));
                Ok(book)
            }
            Err(e) => {
                if let Err(e) = self.inner.store.set_setting(ACCOUNTS_BACKUP_KEY, &raw) {
                    log::warn!("backing up corrupt provider accounts failed: {e}");
                }
                Err(Error::Invalid(format!(
                    "stored provider accounts are unreadable ({e}); raw copy kept under `{ACCOUNTS_BACKUP_KEY}`"
                )))
            }
        }
    }

    fn save_account_book(&self, book: &AccountBook) -> Result<()> {
        let json = serde_json::to_string(book)
            .map_err(|e| Error::Invalid(format!("serializing provider accounts: {e}")))?;
        self.inner.store.set_setting(ACCOUNTS_KEY, &json)?;
        Ok(())
    }

    /// A delayed UI action must not re-open a removed profile or silently run
    /// on a replacement account even if it has the same display name.
    pub(crate) fn ensure_current_account(&self, choice: &crate::AgentChoice) -> Result<()> {
        if let Some(account) = &choice.account
            && (account.provider_id != choice.provider
                || self
                    .account_book()?
                    .find(&choice.provider, &account.id)
                    .is_none())
        {
            return Err(Error::not_found("provider account", &account.id));
        }
        Ok(())
    }

    /// Acquire a short lease on a registered isolated profile. A sign-out
    /// reservation rejects further engine or Settings operations on that profile.
    pub fn use_provider_profile(&self, provider: &str, id: &str) -> Result<ProviderProfileUse> {
        let key = tempa_core::provider_scope(provider, Some(id));
        let mut runtime = self
            .inner
            .account_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if runtime.get(&key).is_some_and(|state| state.disconnecting) {
            return Err(sign_out_blocked());
        }
        let book = self.account_book()?;
        let account = book
            .find(provider, id)
            .ok_or_else(|| Error::not_found("provider account", id))?;
        let home = self.provider_account_dir(account)?;
        let root = self.inner.data_dir.join(ACCOUNTS_DIR);
        for path in [&root, &root.join(provider), &home] {
            isolated_directory(path)
                .map_err(|e| Error::io("checking the isolated account directory", e))?;
        }
        runtime.entry(key.clone()).or_default().in_use += 1;
        Ok(ProviderProfileUse {
            engine: self.clone(),
            key,
            exclusive: false,
        })
    }

    pub(crate) fn use_agent_profile(
        &self,
        choice: &crate::AgentChoice,
    ) -> Result<Option<ProviderProfileUse>> {
        match &choice.account {
            Some(account) if account.provider_id == choice.provider => self
                .use_provider_profile(&choice.provider, &account.id)
                .map(Some),
            Some(account) => Err(Error::not_found("provider account", &account.id)),
            None => Ok(None),
        }
    }

    fn reject_managed_account_override(&self, provider: &str) -> Result<()> {
        if self.settings()?.provider_overrides.iter().any(|o| {
            o.provider_id == provider
                && (o
                    .binary_path
                    .as_deref()
                    .is_some_and(|p| !p.trim().is_empty())
                    || !o.extra_args.is_empty())
        }) {
            return Err(Error::Invalid("Reset this provider’s executable and argument overrides before using a named account.".into()));
        }
        Ok(())
    }

    /// Resolve the built-in vendor CLI again; a stale or overridden caller
    /// cannot send a logout command into an arbitrary executable.
    fn managed_logout_cli(&self, provider: &str, supplied: Option<&Path>) -> Result<PathBuf> {
        self.reject_managed_account_override(provider)?;
        let preset = tempa_acp::presets()
            .into_iter()
            .find(|p| p.id == provider)
            .ok_or_else(|| {
                Error::Invalid("No built-in sign-out command for this provider.".into())
            })?;
        let official = tempa_acp::resolve_program(&preset.cli)
            .and_then(|p| p.canonicalize().ok())
            .ok_or_else(|| {
                Error::Invalid(
                    "The built-in provider CLI is unavailable. The profile was kept.".into(),
                )
            })?;
        if supplied.and_then(|p| p.canonicalize().ok()).as_ref() != Some(&official) {
            return Err(Error::Invalid("The sign-out command does not match the built-in provider CLI. Refresh Settings and try again.".into()));
        }
        Ok(official)
    }

    /// Refuse named managed profiles with nonstandard launch configuration.
    /// Also check the current settings, so an earlier choice cannot outlive a
    /// subsequent override edit. AGY requires a reviewed runtime receipt.
    pub fn validated_account_launch(
        &self,
        choice: &crate::AgentChoice,
    ) -> Result<tempa_acp::AgentLaunch> {
        let mut launch = choice.launch.clone();
        let managed = matches!(
            choice.provider.as_str(),
            "antigravity" | "claude-code" | "codex"
        );
        let Some(account) = choice.account.as_ref().filter(|_| managed) else {
            if choice.provider == "antigravity" {
                return Err(Error::Invalid(tempa_acp::ISOLATION_UNAVAILABLE.into()));
            }
            return Ok(launch);
        };
        self.ensure_current_account(choice)?;
        self.reject_managed_account_override(&choice.provider)?;
        let home = self.provider_account_dir(account)?;
        let Some(mut preset) = tempa_acp::presets()
            .into_iter()
            .find(|p| p.id == choice.provider)
        else {
            return Err(Error::Invalid(
                "This named provider has no managed launcher.".into(),
            ));
        };
        tempa_acp::isolate(
            &choice.provider,
            &mut preset.launch,
            &tempa_acp::Profile {
                dir: Some(&home),
                mode: tempa_acp::AuthMode::OfficialCli,
            },
        );
        let worktree_var = |key: &str| {
            matches!(
                key,
                "TEMPA_PORT"
                    | "TEMPA_BRANCH"
                    | "TEMPA_ROOT_PATH"
                    | "TEMPA_WORKSPACE_PATH"
                    | "TEMPA_WORKSPACE_NAME"
            )
        };
        if launch.program != preset.launch.program
            || launch.args != preset.launch.args
            || !launch.env_remove.iter().all(|name| !name.is_empty())
            || !preset
                .launch
                .env_remove
                .iter()
                .all(|name| launch.env_remove.contains(name))
            || !launch.env.iter().all(|(key, _)| {
                worktree_var(key)
                    || preset
                        .launch
                        .env
                        .iter()
                        .any(|(expected, _)| expected == key)
            })
            || !preset.launch.env.iter().all(|expected| {
                launch
                    .env
                    .iter()
                    .filter(|(key, _)| key == &expected.0)
                    .eq(std::iter::once(expected))
            })
        {
            return Err(Error::Invalid(
                "The managed profile’s launcher no longer matches its approved configuration."
                    .into(),
            ));
        }
        if choice.provider == "antigravity" {
            launch.program = tempa_acp::verified_antigravity_launch(&home, &launch)
                .map_err(|reason| Error::Invalid(reason.into()))?
                .to_string_lossy()
                .into_owned();
        }
        Ok(launch)
    }

    /// A live turn or handshake blocks destructive account actions. Idle
    /// connections are drained during sign-out instead of blocking it.
    pub fn provider_profile_busy(&self, provider: &str, id: &str) -> Result<bool> {
        let key = tempa_core::provider_scope(provider, Some(id));
        let runtime = self
            .inner
            .account_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Ok(runtime
            .get(&key)
            .is_some_and(|s| s.disconnecting || s.in_use > 0)
            || self
                .inner
                .store
                .provider_account_has_running_turn(provider, id)?)
    }

    fn reserve_disconnect(&self, provider: &str, id: &str) -> Result<ProviderProfileUse> {
        let key = tempa_core::provider_scope(provider, Some(id));
        let processes = {
            let mut runtime = self
                .inner
                .account_runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if runtime
                .get(&key)
                .is_some_and(|s| s.in_use > 0 || s.disconnecting)
                || self
                    .inner
                    .store
                    .provider_account_has_running_turn(provider, id)?
            {
                return Err(sign_out_blocked());
            }
            if self.account_book()?.find(provider, id).is_none() {
                return Err(Error::not_found("provider account", id));
            }
            let state = runtime.entry(key.clone()).or_default();
            state.disconnecting = true;
            state.processes.clone()
        };
        let lease = ProviderProfileUse {
            engine: self.clone(),
            key,
            exclusive: true,
        };
        for process in processes {
            if !process.stop_and_wait(Duration::from_secs(5)) {
                return Err(Error::Invalid(
                    "An idle agent has not shut down yet. Try signing out again.".into(),
                ));
            }
        }
        Ok(lease)
    }

    /// Disconnect just this named profile through the vendor CLI (or
    /// Antigravity's isolated file-backed logout). Never use a default login.
    /// If logout fails, retain the account so the user can retry.
    pub fn disconnect_provider_account(
        &self,
        provider: &str,
        id: &str,
        cli: Option<&Path>,
        preferred_fallbacks: &[String],
    ) -> Result<()> {
        // Check before reserving: refusing a custom command must not drain
        // even the targeted profile's idle processes.
        let managed = matches!(provider, "codex" | "claude-code");
        let built_in_cli = managed
            .then(|| self.managed_logout_cli(provider, cli))
            .transpose()?;
        let _reservation = self.reserve_disconnect(provider, id)?;
        let book = self.account_book()?;
        let account = book
            .find(provider, id)
            .ok_or_else(|| Error::not_found("provider account", id))?;
        let dir = self.provider_account_dir(account)?;
        for path in [
            &self.inner.data_dir.join(ACCOUNTS_DIR),
            &self.inner.data_dir.join(ACCOUNTS_DIR).join(provider),
            &dir,
        ] {
            isolated_directory(path)
                .map_err(|e| Error::io("checking the isolated account directory", e))?;
        }
        let profile = tempa_acp::Profile {
            dir: Some(&dir),
            mode: tempa_acp::AuthMode::OfficialCli,
        };
        // Antigravity only removes its isolated on-disk login, so no binary is needed.
        if managed {
            self.reject_managed_account_override(provider)?;
        }
        let cli = match built_in_cli.as_deref().or(cli) {
            Some(cli) => cli,
            None if provider == "antigravity" => Path::new("agy"),
            None => return Err(Error::Invalid(
                "The provider CLI is not available. Install it or refresh Settings, then retry."
                    .into(),
            )),
        };
        if provider == "antigravity" {
            isolated_directory(&dir.join("antigravity-acp"))
                .map_err(|e| Error::io("checking the isolated Antigravity data directory", e))?;
        }
        tempa_acp::logout(provider, cli, &profile)
            .map_err(|e| Error::io("signing out the isolated provider account", e))?;
        self.finish_removing_provider_account(provider, id, Some(preferred_fallbacks))
    }

    /// The Tempa accounts of `provider`, in the order they were added.
    pub fn provider_accounts(&self, provider: &str) -> Result<Vec<ProviderAccount>> {
        Ok(self
            .account_book()?
            .accounts
            .into_iter()
            .filter(|a| a.provider_id == provider)
            .collect())
    }

    /// The account new connections of `provider` run on, if any.
    pub fn active_provider_account(&self, provider: &str) -> Result<Option<ProviderAccount>> {
        let book = self.account_book()?;
        Ok(book
            .active_id(provider)
            .and_then(|id| book.find(provider, id))
            .cloned())
    }

    /// The config home the vendor CLI uses for `account`.
    pub fn provider_account_dir(&self, account: &ProviderAccount) -> Result<PathBuf> {
        account_dir_in(&self.inner.data_dir, account)
            .ok_or_else(|| Error::Invalid(format!("invalid account `{}`", account.id)))
    }

    /// Adds a Tempa account to `provider` and creates its private config home.
    /// An empty `label` becomes `Account N`. The first account of a provider
    /// becomes its active one. The account still has to sign in.
    pub fn add_provider_account(&self, provider: &str, label: &str) -> Result<ProviderAccount> {
        self.add_profile(provider, label, true)
    }

    /// Prepare a profile for the browser login, but don't make an unfinished
    /// attempt the default.
    pub fn add_pending_provider_account(&self, provider: &str) -> Result<ProviderAccount> {
        self.add_profile(provider, "", false)
    }

    fn add_profile(
        &self,
        provider: &str,
        label: &str,
        activate_if_first: bool,
    ) -> Result<ProviderAccount> {
        ensure_supports_accounts(provider)?;
        let _write = self.account_write();
        let mut book = self.account_book()?;
        // Never reuse a deleted profile path, live connection or historical session.
        let id = uuid::Uuid::now_v7().to_string();
        let label = match label.trim() {
            "" => book.next_label(provider),
            text => text.to_owned(),
        };
        let account = ProviderAccount {
            id,
            provider_id: provider.to_owned(),
            label,
        };
        let dir = self.provider_account_dir(&account)?;
        tempa_acp::prepare_profile(provider, &dir, tempa_acp::AuthMode::OfficialCli)
            .map_err(|e| Error::io(format!("creating {}", dir.display()), e))?;
        book.accounts.push(account.clone());
        if activate_if_first && book.active_id(provider).is_none() {
            book.set_active(provider, Some(&account.id));
        }
        if let Err(error) = self.save_account_book(&book) {
            if let Err(cleanup) = std::fs::remove_dir_all(&dir) {
                log::warn!("could not clean up a new unsigned provider profile: {cleanup}");
            }
            return Err(error);
        }
        Ok(account)
    }

    /// Renames account `id` of `provider`.
    pub fn rename_provider_account(&self, provider: &str, id: &str, label: &str) -> Result<()> {
        let label = label.trim();
        if label.is_empty() {
            return Err(Error::Invalid("an account needs a name".to_owned()));
        }
        let _write = self.account_write();
        let mut book = self.account_book()?;
        let account = book
            .accounts
            .iter_mut()
            .find(|a| a.provider_id == provider && a.id == id)
            .ok_or_else(|| Error::not_found("account", id))?;
        account.label = label.to_owned();
        self.save_account_book(&book)
    }

    /// Use the first completed sign-in without changing a chosen default.
    pub fn activate_provider_account_if_unset(&self, provider: &str, id: &str) -> Result<bool> {
        let _write = self.account_write();
        let mut book = self.account_book()?;
        if book.find(provider, id).is_none() {
            return Err(Error::not_found("account", id));
        }
        if book.active_id(provider).is_some() {
            return Ok(false);
        }
        book.set_active(provider, Some(id));
        self.save_account_book(&book)?;
        Ok(true)
    }

    /// Makes account `id` the one new connections of `provider` run on.
    pub fn set_active_provider_account(&self, provider: &str, id: &str) -> Result<()> {
        let _write = self.account_write();
        let mut book = self.account_book()?;
        if book.find(provider, id).is_none() {
            return Err(Error::not_found("account", id));
        }
        book.set_active(provider, Some(id));
        self.save_account_book(&book)
    }

    /// Forgets account `id` of `provider` and deletes its config home. Sign it
    /// out through the CLI first: on macOS Claude Code keeps the credential in
    /// the Keychain, outside the folder. Another account becomes active when
    /// the removed one was.
    pub fn remove_provider_account(&self, provider: &str, id: &str) -> Result<()> {
        let _reservation = self.reserve_disconnect(provider, id)?;
        self.finish_removing_provider_account(provider, id, None)
    }

    fn finish_removing_provider_account(
        &self,
        provider: &str,
        id: &str,
        preferred_fallbacks: Option<&[String]>,
    ) -> Result<()> {
        let _write = self.account_write();
        let mut book = self.account_book()?;
        let account = book
            .find(provider, id)
            .cloned()
            .ok_or_else(|| Error::not_found("account", id))?;
        let dir = self.provider_account_dir(&account)?;
        // Move the profile out of service before updating the registry. If
        // the registry write fails we can restore its now signed-out profile.
        let retired = dir.with_file_name(format!("removing-{}", account.id));
        let staged = match std::fs::rename(&dir, &retired) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(Error::io(
                    "staging the isolated provider profile for removal",
                    e,
                ));
            }
        };
        let was_active = book.active_id(provider) == Some(id);
        book.accounts
            .retain(|a| !(a.provider_id == provider && a.id == id));
        if was_active {
            let next = match preferred_fallbacks {
                Some(preferred) => preferred
                    .iter()
                    .find(|id| book.find(provider, id).is_some())
                    .cloned(),
                None => book
                    .accounts
                    .iter()
                    .find(|a| a.provider_id == provider)
                    .map(|a| a.id.clone()),
            };
            book.set_active(provider, next.as_deref());
        }
        if let Err(err) = self.save_account_book(&book) {
            if staged && let Err(rollback) = std::fs::rename(&retired, &dir) {
                log::warn!(
                    "restoring an isolated profile after a registry write failure: {rollback}"
                );
            }
            return Err(err);
        }
        if staged && let Err(err) = std::fs::remove_dir_all(&retired) {
            log::warn!("could not clean up a signed-out isolated profile: {err}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> (tempfile::TempDir, Engine) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        (dir, engine)
    }

    #[test]
    fn only_claude_code_and_antigravity_are_managed() {
        assert!(is_managed_provider("claude-code"));
        assert!(is_managed_provider("antigravity"));
        assert!(!is_managed_provider("codex"));
        assert!(supports_accounts("codex"));
        assert!(supports_accounts("opencode"));
        assert!(!supports_accounts("fx"));
        let (_d, engine) = engine();
        assert!(engine.add_provider_account("fx", "").is_err());
        assert!(engine.add_provider_account("codex", "Work").is_ok());
    }

    #[test]
    fn first_account_is_active_and_gets_a_private_home() {
        let (d, engine) = engine();
        assert!(
            engine
                .active_provider_account("claude-code")
                .unwrap()
                .is_none()
        );
        let a = engine.add_provider_account("claude-code", "").unwrap();
        assert!(is_safe_id(&a.id));
        assert_eq!(a.label, "Account 1");
        let b = engine
            .add_provider_account("claude-code", " Work ")
            .unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(b.label, "Work");
        assert_eq!(
            engine.active_provider_account("claude-code").unwrap(),
            Some(a.clone())
        );
        let dir = engine.provider_account_dir(&a).unwrap();
        assert_eq!(dir, d.path().join("accounts/claude-code").join(&a.id));
        assert!(dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Providers keep separate lists.
        assert!(engine.provider_accounts("antigravity").unwrap().is_empty());
        assert_eq!(engine.provider_accounts("claude-code").unwrap(), [a, b]);
    }

    #[test]
    fn simultaneous_account_adds_keep_every_profile_and_one_active_choice() {
        let (_d, engine) = engine();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|threads| {
            for _ in 0..8 {
                threads.spawn(|| {
                    start.wait();
                    engine.add_provider_account("codex", "").unwrap();
                });
            }
        });
        let accounts = engine.provider_accounts("codex").unwrap();
        assert_eq!(accounts.len(), 8);
        assert_eq!(
            accounts
                .iter()
                .map(|a| &a.label)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            8
        );
        assert_eq!(
            engine.active_provider_account("codex").unwrap().as_ref(),
            accounts.first()
        );
    }

    #[test]
    fn named_disconnect_removes_one_of_twelve_keeps_history_and_uses_connected_fallback() {
        let (_d, engine) = engine();
        let incomplete = engine.add_pending_provider_account("antigravity").unwrap();
        let accounts: Vec<_> = (0..12)
            .map(|i| {
                engine
                    .add_provider_account("antigravity", &format!("Google {i}"))
                    .unwrap()
            })
            .collect();
        let first = &accounts[0];
        let second = &accounts[1];
        let first_dir = engine.provider_account_dir(first).unwrap();
        let second_dir = engine.provider_account_dir(second).unwrap();
        std::fs::write(
            first_dir.join("antigravity-acp/acp_token.json"),
            "dummy one",
        )
        .unwrap();
        std::fs::write(
            second_dir.join("antigravity-acp/acp_token.json"),
            "dummy two",
        )
        .unwrap();
        let claude = engine
            .add_provider_account("claude-code", "Claude team")
            .unwrap();
        let codex = engine
            .add_provider_account("codex", "ChatGPT work")
            .unwrap();
        let work = tempfile::tempdir().unwrap();
        let project = engine.add_project(work.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Keep me", crate::Isolation::ProjectRoot)
            .unwrap();
        let agents = engine.workspace_agents();
        let choice = agents
            .iter()
            .find(|agent| agent.account_id() == Some(&first.id))
            .unwrap();

        // Both setup/connection work and a running turn reject sign-out.
        let launch = engine
            .use_provider_profile("antigravity", &first.id)
            .unwrap();
        assert!(
            engine
                .disconnect_provider_account(
                    "antigravity",
                    &first.id,
                    None,
                    std::slice::from_ref(&second.id)
                )
                .is_err()
        );
        drop(launch);
        // Simulate history from the previous version without letting the
        // unsupported AGY runtime create a session or start a turn today.
        let now = tempa_core::now_ms();
        let session = tempa_core::ProviderSession {
            id: tempa_core::ProviderSessionId::generate(),
            thread_id: thread.id.clone(),
            provider: first.provider_id.clone(),
            account_id: Some(first.id.clone()),
            model: "former-model".into(),
            native_session_id: None,
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
            created_at: now,
        };
        engine.store().upsert_session(&session).unwrap();
        let run = tempa_core::Run {
            id: tempa_core::RunId::generate(),
            thread_id: thread.id.clone(),
            ordinal: 1,
            session_id: session.id.clone(),
            status: tempa_core::RunStatus::Running,
            started_at: now,
            finished_at: None,
        };
        engine.store().insert_run(&run).unwrap();
        engine
            .store()
            .insert_item(&tempa_core::Item {
                id: tempa_core::ItemId::generate(),
                thread_id: thread.id.clone(),
                run_id: Some(run.id),
                run_ordinal: 1,
                session_id: Some(session.id),
                kind: tempa_core::ItemKind::UserMessage,
                text: "Keep this message".into(),
                detail: None,
                status: tempa_core::ItemStatus::Completed,
                run_status: Some(tempa_core::RunStatus::Running),
                created_at: now,
            })
            .unwrap();
        assert!(
            engine
                .disconnect_provider_account(
                    "antigravity",
                    &first.id,
                    None,
                    std::slice::from_ref(&second.id)
                )
                .is_err()
        );
        assert!(first_dir.join("antigravity-acp/acp_token.json").is_file());
        let run = engine.store().latest_run(&thread.id).unwrap().unwrap();
        engine
            .store()
            .finish_run(
                &run.id,
                tempa_core::RunStatus::Completed,
                tempa_core::now_ms(),
            )
            .unwrap();

        // Never pick the pending profile, even though it was the first one added.
        engine
            .disconnect_provider_account(
                "antigravity",
                &first.id,
                None,
                std::slice::from_ref(&second.id),
            )
            .unwrap();
        assert!(!first_dir.exists());
        assert!(second_dir.join("antigravity-acp/acp_token.json").is_file());
        assert_eq!(
            engine
                .active_provider_account("antigravity")
                .unwrap()
                .as_ref(),
            Some(second)
        );
        assert!(engine.provider_account_dir(&incomplete).unwrap().exists());
        assert!(engine.provider_account_dir(&claude).unwrap().exists());
        assert!(engine.provider_account_dir(&codex).unwrap().exists());
        assert_eq!(engine.provider_accounts("antigravity").unwrap().len(), 12);
        assert_eq!(engine.thread_of(&thread.id).unwrap().title, "Keep me");
        assert!(
            engine
                .store()
                .list_items(&thread.id)
                .unwrap()
                .iter()
                .any(|item| item.text == "Keep this message")
        );
        assert!(
            engine
                .begin_turn(&thread.id, choice, "stale choice", true)
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn named_vendor_logout_rejects_wrong_binary_and_override_without_touching_other_profiles() {
        use std::os::unix::fs::PermissionsExt as _;
        let (d, engine) = engine();
        let fake = d.path().join("fake-vendor");
        let ran = d.path().join("fake-must-not-run");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\n: > '{}'\nexit 0\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        for provider in ["codex", "claude-code"] {
            let first = engine.add_provider_account(provider, "First").unwrap();
            let other = engine.add_provider_account(provider, "Other").unwrap();
            let other_use = engine.use_provider_profile(provider, &other.id).unwrap();
            let first_dir = engine.provider_account_dir(&first).unwrap();
            let other_dir = engine.provider_account_dir(&other).unwrap();
            std::fs::write(other_dir.join("fixture-kept"), "unchanged").unwrap();
            assert!(
                engine
                    .disconnect_provider_account(provider, &first.id, Some(&fake), &[])
                    .is_err()
            );
            let mut settings = engine.settings().unwrap();
            settings.provider_overrides.push(crate::ProviderOverride {
                provider_id: provider.into(),
                binary_path: Some(fake.to_string_lossy().into_owned()),
                extra_args: Vec::new(),
            });
            engine.save_settings(&settings).unwrap();
            let error = engine
                .disconnect_provider_account(provider, &first.id, Some(&fake), &[])
                .unwrap_err();
            assert!(error.to_string().contains("overrides"));
            assert_eq!(engine.provider_accounts(provider).unwrap().len(), 2);
            assert_eq!(
                engine.active_provider_account(provider).unwrap().as_ref(),
                Some(&first)
            );
            assert!(first_dir.is_dir());
            assert_eq!(
                std::fs::read_to_string(other_dir.join("fixture-kept")).unwrap(),
                "unchanged"
            );
            assert!(engine.provider_profile_busy(provider, &other.id).unwrap());
            drop(other_use);
        }
        assert!(!ran.exists());
    }

    #[test]
    fn named_account_launchers_reject_overrides_and_mutated_args_or_environment() {
        let (_d, engine) = engine();
        let account = engine.add_pending_provider_account("codex").unwrap();
        let choice = engine
            .workspace_agents()
            .into_iter()
            .find(|c| c.account_id() == Some(&account.id))
            .unwrap();
        assert!(engine.validated_account_launch(&choice).is_ok());
        let mut changed = choice.clone();
        changed.launch.args.push("--unsupported-override".into());
        assert!(engine.validated_account_launch(&changed).is_err());
        let mut changed = choice.clone();
        changed.launch.env.push((
            "OPENAI_API_KEY".into(),
            "synthetic-invalid-credential".into(),
        ));
        assert!(engine.validated_account_launch(&changed).is_err());
        let mut settings = engine.settings().unwrap();
        settings.provider_overrides.push(crate::ProviderOverride {
            provider_id: "codex".into(),
            binary_path: None,
            extra_args: vec!["--unsupported-override".into()],
        });
        engine.save_settings(&settings).unwrap();
        assert!(
            engine.validated_account_launch(&choice).is_err(),
            "stale choice cannot avoid a newly saved override"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unapproved_antigravity_runtime_cannot_start_a_managed_chat_or_login() {
        use std::os::unix::fs::PermissionsExt as _;
        let (d, engine) = engine();
        let one = engine.add_pending_provider_account("antigravity").unwrap();
        let other = engine.add_pending_provider_account("antigravity").unwrap();
        let project = engine.add_project(d.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Fixture", crate::Isolation::ProjectRoot)
            .unwrap();
        for account in [&one, &other] {
            let dir = engine.provider_account_dir(account).unwrap();
            std::fs::write(dir.join("antigravity-acp/acp_token.json"), "synthetic").unwrap();
            std::fs::write(dir.join(".tempa-local-login-completed"), "").unwrap();
        }
        let fixture = d.path().join("mock-agy");
        let ran = d.path().join("mock-should-never-run");
        std::fs::write(&fixture, format!("#!/bin/sh\n: > '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o700)).unwrap();
        for account in [&one, &other] {
            let dir = engine.provider_account_dir(account).unwrap();
            let profile = tempa_acp::Profile {
                dir: Some(&dir),
                mode: tempa_acp::AuthMode::OfficialCli,
            };
            assert!(tempa_acp::login_command("antigravity", &fixture, &profile).is_none());
            let choice = engine
                .workspace_agents()
                .into_iter()
                .find(|c| c.account_id() == Some(&account.id))
                .unwrap();
            let error = match engine.connect(&choice, d.path()) {
                Ok(_) => panic!("a managed profile unexpectedly launched"),
                Err(error) => error,
            };
            assert!(error.to_string().contains("no verified support"));
            assert!(
                engine
                    .begin_turn(&thread.id, &choice, "Offline fixture", false)
                    .is_err()
            );
            assert!(
                engine
                    .connect_side_chat(&thread.id, &choice, d.path())
                    .is_err()
            );
        }
        assert!(engine.store().list_runs(&thread.id).unwrap().is_empty());
        assert!(engine.store().list_items(&thread.id).unwrap().is_empty());

        // An alternate on-disk command can't bypass that check either.
        let mut choice = engine
            .workspace_agents()
            .into_iter()
            .find(|c| c.account_id() == Some(&one.id))
            .unwrap();
        choice.launch.program = fixture.to_string_lossy().into_owned();
        assert!(engine.connect(&choice, d.path()).is_err());
        assert!(!ran.exists());
        assert!(
            engine
                .provider_account_dir(&other)
                .unwrap()
                .join("antigravity-acp/acp_token.json")
                .is_file()
        );
    }

    #[test]
    fn antigravity_account_gets_file_based_sign_in_settings() {
        let (_d, engine) = engine();
        let a = engine.add_provider_account("antigravity", "").unwrap();
        let dir = engine.provider_account_dir(&a).unwrap();
        assert!(dir.join("antigravity-acp/settings.json").is_file());
    }

    #[test]
    fn switching_renaming_and_removing() {
        let (_d, engine) = engine();
        let a = engine.add_provider_account("antigravity", "").unwrap();
        let b = engine.add_provider_account("antigravity", "").unwrap();
        engine
            .set_active_provider_account("antigravity", &b.id)
            .unwrap();
        assert_eq!(
            engine
                .active_provider_account("antigravity")
                .unwrap()
                .unwrap()
                .id,
            b.id
        );
        assert!(
            engine
                .set_active_provider_account("antigravity", "nope")
                .is_err()
        );
        engine
            .rename_provider_account("antigravity", &a.id, "Personal")
            .unwrap();
        assert!(
            engine
                .rename_provider_account("antigravity", &a.id, " ")
                .is_err()
        );

        let b_dir = engine.provider_account_dir(&b).unwrap();
        engine
            .remove_provider_account("antigravity", &b.id)
            .unwrap();
        assert!(!b_dir.exists());
        let active = engine
            .active_provider_account("antigravity")
            .unwrap()
            .unwrap();
        assert_eq!(
            (active.id.as_str(), active.label.as_str()),
            (a.id.as_str(), "Personal")
        );

        // Display labels can be reused, but identity and config homes must never be.
        let c = engine.add_provider_account("antigravity", "").unwrap();
        assert_ne!(c.id, b.id);
        assert_ne!(engine.provider_account_dir(&c).unwrap(), b_dir);

        engine
            .remove_provider_account("antigravity", &a.id)
            .unwrap();
        engine
            .remove_provider_account("antigravity", &c.id)
            .unwrap();
        assert!(
            engine
                .active_provider_account("antigravity")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn tampered_ids_never_become_paths() {
        let (_d, engine) = engine();
        let raw = r#"{"accounts":[{"id":"../../etc","provider_id":"claude-code","label":"x"},{"id":"ok","provider_id":"fx","label":"y"}],"active":[{"provider_id":"claude-code","account_id":"../../etc"}]}"#;
        engine.inner.store.set_setting(ACCOUNTS_KEY, raw).unwrap();
        assert!(engine.provider_accounts("claude-code").unwrap().is_empty());
        assert!(engine.provider_accounts("fx").unwrap().is_empty());
        assert!(
            engine
                .active_provider_account("claude-code")
                .unwrap()
                .is_none()
        );
        let bad = ProviderAccount {
            id: "../x".into(),
            provider_id: "claude-code".into(),
            label: String::new(),
        };
        assert!(engine.provider_account_dir(&bad).is_err());
    }

    fn env_of<'a>(choice: &'a crate::AgentChoice, key: &str) -> Option<&'a str> {
        choice
            .launch
            .env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn agents_run_on_the_active_tempa_account() {
        let (d, engine) = engine();
        let choice = |id: &str| {
            engine
                .agents()
                .into_iter()
                .find(|c| c.id == id)
                .expect("preset exists")
        };
        // No account yet: the terminal's login is never used as a fallback.
        let claude = choice("claude-code");
        assert!(claude.needs_account);
        assert!(claude.account.is_none());
        assert!(env_of(&claude, "CLAUDE_CONFIG_DIR").is_none());
        let err = engine.connect(&claude, d.path()).unwrap_err();
        assert!(err.to_string().contains("Tempa account"), "{err}");
        // Other providers keep the default account.
        let codex = choice("codex");
        assert!(!codex.needs_account);
        assert!(env_of(&codex, "CODEX_HOME").is_none());

        let a = engine.add_provider_account("claude-code", "").unwrap();
        let b = engine.add_provider_account("claude-code", "").unwrap();
        let claude = choice("claude-code");
        assert!(!claude.needs_account);
        assert_eq!(claude.account.as_ref(), Some(&a));
        let a_dir = engine.provider_account_dir(&a).unwrap();
        assert_eq!(
            env_of(&claude, "CLAUDE_CONFIG_DIR"),
            Some(a_dir.to_string_lossy().as_ref())
        );
        assert!(env_of(&claude, "HOME").is_none());
        assert!(
            claude
                .launch
                .env_remove
                .iter()
                .any(|v| v == "ANTHROPIC_API_KEY")
        );

        engine
            .set_active_provider_account("claude-code", &b.id)
            .unwrap();
        let b_dir = engine.provider_account_dir(&b).unwrap();
        assert_eq!(
            env_of(&choice("claude-code"), "CLAUDE_CONFIG_DIR"),
            Some(b_dir.to_string_lossy().as_ref())
        );

        let agy_account = engine.add_provider_account("antigravity", "").unwrap();
        let agy_dir = engine.provider_account_dir(&agy_account).unwrap();
        let agy = choice("antigravity");
        let dir_arg = agy_dir.to_string_lossy().into_owned();
        assert_eq!(
            agy.launch.args,
            [
                "acp",
                "--gemini-dir",
                dir_arg.as_str(),
                "--app-data-dir",
                "antigravity-acp"
            ]
        );
    }

    #[test]
    fn corrupt_book_is_backed_up() {
        let (_d, engine) = engine();
        engine
            .inner
            .store
            .set_setting(ACCOUNTS_KEY, "{oops")
            .unwrap();
        assert!(engine.provider_accounts("claude-code").is_err());
        assert_eq!(
            engine
                .inner
                .store
                .get_setting(ACCOUNTS_BACKUP_KEY)
                .unwrap()
                .as_deref(),
            Some("{oops")
        );
    }

    #[test]
    fn codex_chat_choices_use_the_same_private_home_as_each_login() {
        let (_data, engine) = engine();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        let personal = engine.add_provider_account("codex", "Personal").unwrap();
        let choices = engine.workspace_agents();
        let codex: Vec<_> = choices
            .iter()
            .filter(|choice| choice.provider == "codex")
            .collect();
        assert_eq!(codex.len(), 3);
        assert_eq!(codex[0].id, "codex");
        assert!(codex[0].account.is_none());
        assert!(env_of(codex[0], "CODEX_HOME").is_none());

        for (account, choice) in [work, personal].iter().zip(&codex[1..]) {
            assert_eq!(choice.id, format!("codex@{}", account.id));
            assert_eq!(choice.label, format!("Codex ({})", account.label));
            let dir = engine.provider_account_dir(account).unwrap();
            let profile = tempa_acp::Profile {
                dir: Some(&dir),
                mode: tempa_acp::AuthMode::OfficialCli,
            };
            let login = tempa_acp::login_command("codex", Path::new("codex"), &profile).unwrap();
            assert_eq!(login.args, ["login"]);
            assert!(
                login
                    .env
                    .iter()
                    .any(|(k, v)| k == "CODEX_HOME" && Path::new(v) == dir)
            );
            assert_eq!(env_of(choice, "CODEX_HOME"), dir.to_str());
        }
        assert_ne!(
            env_of(codex[1], "CODEX_HOME"),
            env_of(codex[2], "CODEX_HOME")
        );
    }

    #[test]
    fn workspace_agents_expand_all_accounts_across_providers() {
        let (_d, engine) = engine();
        let a1 = engine.add_provider_account("antigravity", "Work").unwrap();
        let a2 = engine
            .add_provider_account("antigravity", "Personal")
            .unwrap();
        engine
            .set_active_provider_account("antigravity", &a2.id)
            .unwrap();

        let c1 = engine
            .add_provider_account("claude-code", "Team A")
            .unwrap();
        let c2 = engine
            .add_provider_account("claude-code", "Team B")
            .unwrap();

        let o1 = engine.add_provider_account("opencode", "Side").unwrap();

        let ws = engine.workspace_agents();
        let agy: Vec<&crate::AgentChoice> =
            ws.iter().filter(|c| c.provider == "antigravity").collect();
        assert_eq!(agy.len(), 2);
        // Active (default) account is listed first.
        assert_eq!(agy[0].id, format!("antigravity@{}", a2.id));
        assert_eq!(agy[0].label, "Antigravity (Personal)");
        assert_eq!(agy[1].id, format!("antigravity@{}", a1.id));
        assert_eq!(agy[1].label, "Antigravity (Work)");
        assert_ne!(env_of(agy[0], "GEMINI_HOME"), env_of(agy[1], "GEMINI_HOME"));

        let claude: Vec<&crate::AgentChoice> =
            ws.iter().filter(|c| c.provider == "claude-code").collect();
        assert_eq!(claude.len(), 2);
        assert_eq!(claude[0].id, format!("claude-code@{}", c1.id));
        assert_eq!(claude[1].id, format!("claude-code@{}", c2.id));
        assert_ne!(
            env_of(claude[0], "CLAUDE_CONFIG_DIR"),
            env_of(claude[1], "CLAUDE_CONFIG_DIR")
        );

        // Non-managed provider keeps default terminal choice AND adds isolated account choice.
        let opencode: Vec<&crate::AgentChoice> =
            ws.iter().filter(|c| c.provider == "opencode").collect();
        assert_eq!(opencode.len(), 2);
        assert_eq!(opencode[0].id, "opencode");
        assert!(opencode[0].account.is_none());
        assert_eq!(opencode[1].id, format!("opencode@{}", o1.id));
        assert_eq!(opencode[1].label, "OpenCode (Side)");
        assert!(env_of(opencode[1], "XDG_CONFIG_HOME").is_some());
    }
}

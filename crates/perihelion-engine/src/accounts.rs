//! Perihelion-owned provider accounts.
//!
//! For the providers in [`MANAGED_PROVIDERS`] Perihelion never uses the account the
//! user signed in to in their terminal. Each Perihelion account is a private config
//! home under `data_dir/accounts/<provider>/<account>`, and the vendor CLI is
//! pointed at it through its own variables and flags (see
//! [`perihelion_acp::isolate`]). The CLI signs in, stores and refreshes its own
//! credentials there (or, for Claude Code on macOS, in a Keychain item scoped
//! to that directory); Perihelion only starts the CLI and never reads them.
//!
//! A provider can have several accounts; one of them is active and every new
//! agent connection of that provider runs on it.

use perihelion_acp::WeakAgentProcess;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

const ACCOUNTS_KEY: &str = "provider_accounts";
const ACCOUNTS_BACKUP_KEY: &str = "provider_accounts_corrupt_backup";
/// Folder under the data directory that holds every account's config home.
const ACCOUNTS_DIR: &str = "accounts";

/// Providers whose agents only run on Perihelion's own accounts.
pub const MANAGED_PROVIDERS: [&str; 2] = ["claude-code", "antigravity"];

/// Providers that support isolated Perihelion accounts (either exclusively, for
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

/// Whether `provider` runs on Perihelion's own accounts instead of the terminal's.
pub fn is_managed_provider(provider: &str) -> bool {
    MANAGED_PROVIDERS.contains(&provider)
}

/// Whether `provider` supports isolated Perihelion accounts.
pub fn supports_accounts(provider: &str) -> bool {
    MULTI_ACCOUNT_PROVIDERS.contains(&provider)
}

/// The instances `provider` has: its own sign-in, `None`, and each account. An
/// agent that runs only on accounts has its own sign-in only until it has one.
pub fn instances<'a>(
    provider: &str,
    accounts: &'a [ProviderAccount],
) -> impl Iterator<Item = Option<&'a ProviderAccount>> {
    let accounts = if supports_accounts(provider) {
        accounts
    } else {
        &[]
    };
    let own = !is_managed_provider(provider) || accounts.is_empty();
    own.then_some(None)
        .into_iter()
        .chain(accounts.iter().map(Some))
}

/// Providers using the new guided named workflow. The existing Antigravity
/// flow does not use these settings, leases, or launch policies.
pub fn supported_named_provider(provider: &str) -> bool {
    matches!(provider, "codex" | "claude-code")
}

/// One Perihelion account of a provider.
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
    pending_supported: Vec<ActiveAccount>,
    // Last explicit scoped status for the supported providers only. This is
    // evidence for local UI choices, not a substitute for preflight on send.
    observed_supported: Vec<ActiveAccount>,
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
            "{provider} does not support Perihelion accounts"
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
        if !supported_named_provider(provider) {
            return Err(Error::Invalid(
                "This account does not use the supported named flow.".into(),
            ));
        }
        let key = perihelion_core::provider_scope(provider, Some(id));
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
        if !supported_named_provider(&choice.provider) {
            return Ok(None);
        }
        match &choice.account {
            Some(account) if account.provider_id == choice.provider => self
                .use_provider_profile(&choice.provider, &account.id)
                .map(Some),
            Some(account) => Err(Error::not_found("provider account", &account.id)),
            None => Ok(None),
        }
    }

    /// A live turn or handshake blocks destructive account actions. Idle
    /// connections are drained during sign-out instead of blocking it.
    pub fn provider_profile_busy(&self, provider: &str, id: &str) -> Result<bool> {
        let key = perihelion_core::provider_scope(provider, Some(id));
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
        let key = perihelion_core::provider_scope(provider, Some(id));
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

    fn reject_managed_account_override(&self, provider: &str, id: &str) -> Result<()> {
        let instance = perihelion_core::provider_scope(provider, Some(id));
        if self.settings()?.override_of(&instance).is_some_and(|o| {
            o.binary_path
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
                || !o.extra_args.is_empty()
        }) {
            return Err(Error::Invalid("Reset this provider’s executable and argument overrides before using a named account.".into()));
        }
        Ok(())
    }

    /// Resolve the built-in vendor CLI again; a stale or overridden caller
    /// cannot send a logout command into an arbitrary executable.
    fn managed_logout_cli(
        &self,
        provider: &str,
        id: &str,
        supplied: Option<&Path>,
    ) -> Result<PathBuf> {
        self.reject_managed_account_override(provider, id)?;
        let preset = perihelion_acp::presets()
            .into_iter()
            .find(|p| p.id == provider)
            .ok_or_else(|| {
                Error::Invalid("No built-in sign-out command for this provider.".into())
            })?;
        let official = perihelion_acp::resolve_program(&preset.cli)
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
    /// subsequent override edit. Only named Codex and Claude use this gate.
    pub fn validated_account_launch(
        &self,
        choice: &crate::AgentChoice,
    ) -> Result<perihelion_acp::AgentLaunch> {
        let launch = choice.launch.clone();
        let managed = supported_named_provider(&choice.provider);
        let Some(account) = choice.account.as_ref().filter(|_| managed) else {
            return Ok(launch);
        };
        self.ensure_current_account(choice)?;
        if self.supported_profile_pending(&choice.provider, &account.id)? {
            return Err(Error::Invalid(
                "Finish sign-in before using this account.".into(),
            ));
        }
        self.reject_managed_account_override(&choice.provider, &account.id)?;
        let home = self.provider_account_dir(account)?;
        let Some(mut preset) = perihelion_acp::presets()
            .into_iter()
            .find(|p| p.id == choice.provider)
        else {
            return Err(Error::Invalid(
                "This named provider has no managed launcher.".into(),
            ));
        };
        perihelion_acp::isolate(
            &choice.provider,
            &mut preset.launch,
            &perihelion_acp::Profile {
                dir: Some(&home),
                mode: perihelion_acp::AuthMode::OfficialCli,
            },
        );
        let worktree_var = |key: &str| {
            let name = key
                .strip_prefix("PERIHELION_")
                .or_else(|| key.strip_prefix("TEMPA_"));
            matches!(
                name,
                Some("PORT" | "BRANCH" | "ROOT_PATH" | "WORKSPACE_PATH" | "WORKSPACE_NAME")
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
        Ok(launch)
    }

    /// Fresh scoped sign-in check on explicit supported-provider sends.
    /// Legacy providers do not gain any new probe or launch gate.
    pub fn preflight_supported_prompt(
        &self,
        choice: &crate::AgentChoice,
    ) -> Result<Option<ProviderProfileUse>> {
        let Some(account) = choice
            .account
            .as_ref()
            .filter(|_| supported_named_provider(&choice.provider))
        else {
            return Ok(None);
        };
        let lease = self.use_provider_profile(&choice.provider, &account.id)?;
        self.validated_account_launch(choice)?;
        let cli = perihelion_acp::presets()
            .into_iter()
            .find(|p| p.id == choice.provider)
            .and_then(|p| perihelion_acp::resolve_program(&p.cli))
            .ok_or_else(|| Error::Invalid("The provider CLI is unavailable.".into()))?;
        let dir = self.provider_account_dir(account)?;
        let signed_in = matches!(
            perihelion_acp::status(
                &choice.provider,
                &cli,
                &perihelion_acp::Profile {
                    dir: Some(&dir),
                    mode: perihelion_acp::AuthMode::OfficialCli
                },
                &[],
                Duration::from_secs(8)
            ),
            perihelion_acp::AuthStatus::SignedIn { .. }
        );
        let _ = self.record_supported_account_status(&choice.provider, &account.id, signed_in);
        if !signed_in {
            return Err(Error::Invalid(
                "Reconnect this named account in Settings → Providers.".into(),
            ));
        }
        Ok(Some(lease))
    }

    /// Cache the last non-secret result of an explicit scoped Codex/Claude
    /// status check. The caller must have checked this registered profile, not
    /// the vendor's terminal account. Never use this cache instead of send
    /// preflight.
    pub fn record_supported_account_status(
        &self,
        provider: &str,
        id: &str,
        signed_in: bool,
    ) -> Result<()> {
        if !supported_named_provider(provider) {
            return Ok(());
        }
        let _write = self.account_write();
        let mut book = self.account_book()?;
        if book.find(provider, id).is_none() {
            return Err(Error::not_found("provider account", id));
        }
        let entry = ActiveAccount {
            provider_id: provider.into(),
            account_id: id.into(),
        };
        if signed_in == book.observed_supported.contains(&entry) {
            return Ok(());
        }
        if signed_in {
            book.observed_supported.push(entry);
        } else {
            book.observed_supported.retain(|old| old != &entry);
        }
        self.save_account_book(&book)
    }

    /// Local-only approval for selecting a project default. No process runs.
    pub fn supported_account_last_verified(&self, provider: &str, id: &str) -> Result<bool> {
        if !supported_named_provider(provider) {
            return Ok(false);
        }
        let book = self.account_book()?;
        let matches =
            |entry: &ActiveAccount| entry.provider_id == provider && entry.account_id == id;
        Ok(book.find(provider, id).is_some()
            && !book.pending_supported.iter().any(matches)
            && book.observed_supported.iter().any(matches))
    }

    /// True only for a profile created in the new, not-yet-verified flow.
    pub fn supported_profile_pending(&self, provider: &str, id: &str) -> Result<bool> {
        if !supported_named_provider(provider) {
            return Ok(false);
        }
        Ok(self
            .account_book()?
            .pending_supported
            .iter()
            .any(|entry| entry.provider_id == provider && entry.account_id == id))
    }

    pub fn pending_supported_profiles(&self) -> Result<Vec<String>> {
        Ok(self
            .account_book()?
            .pending_supported
            .into_iter()
            .filter(|entry| supported_named_provider(&entry.provider_id))
            .map(|entry| {
                perihelion_core::provider_scope(&entry.provider_id, Some(&entry.account_id))
            })
            .collect())
    }

    /// The caller must have observed the official CLI report signed in for
    /// this exact account. Merely creating a profile never makes it active.
    pub fn confirm_supported_profile(&self, provider: &str, id: &str) -> Result<bool> {
        if !supported_named_provider(provider) {
            return Ok(false);
        }
        let _write = self.account_write();
        let mut book = self.account_book()?;
        if book.find(provider, id).is_none() {
            return Err(Error::not_found("provider account", id));
        }
        let before = book.pending_supported.len();
        book.pending_supported
            .retain(|entry| !(entry.provider_id == provider && entry.account_id == id));
        if before == book.pending_supported.len() {
            return Ok(false);
        }
        if book.active_id(provider).is_none() {
            book.set_active(provider, Some(id));
        }
        self.save_account_book(&book)?;
        Ok(true)
    }

    /// Sign out only this supported named account using the built-in resolved
    /// CLI. A failure retains the local profile and all of its history.
    pub fn disconnect_supported_profile(
        &self,
        provider: &str,
        id: &str,
        cli: Option<&Path>,
        preferred: &[String],
    ) -> Result<bool> {
        if !supported_named_provider(provider) {
            return Err(Error::Invalid(
                "This provider does not use the supported named logout.".into(),
            ));
        }
        let book = self.account_book()?;
        let listed = book.find(provider, id);
        let dir = listed.map(|a| self.provider_account_dir(a)).transpose()?;
        // Signed out and deleted before, by a removal that failed after it.
        if dir.is_some_and(|dir| {
            std::fs::symlink_metadata(dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        }) {
            let _reservation = self.reserve_disconnect(provider, id)?;
            self.remove_account_with_fallback(provider, id, Some(preferred))?;
            return Ok(false);
        }
        let cli = self.managed_logout_cli(provider, id, cli)?;
        let _reservation = self.reserve_disconnect(provider, id)?;
        let book = self.account_book()?;
        let account = book
            .find(provider, id)
            .ok_or_else(|| Error::not_found("provider account", id))?;
        let dir = self.provider_account_dir(account)?;
        let root = self.inner.data_dir.join(ACCOUNTS_DIR);
        for path in [&root, &root.join(provider), &dir] {
            isolated_directory(path)
                .map_err(|e| Error::io("checking the isolated account directory", e))?;
        }
        self.reject_managed_account_override(provider, id)?;
        // A variable that can't be read does not hold the sign-out back: the
        // folder alone says which login ends.
        let vars = self
            .instance_env(&perihelion_core::provider_scope(provider, Some(id)))
            .unwrap_or_default();
        perihelion_acp::logout(
            provider,
            &cli,
            &perihelion_acp::Profile {
                dir: Some(&dir),
                mode: perihelion_acp::AuthMode::OfficialCli,
            },
            &vars,
        )
        .map_err(|e| Error::io("signing out the isolated provider account", e))?;
        self.remove_account_with_fallback(provider, id, Some(preferred))?;
        Ok(true)
    }

    /// The Perihelion accounts of `provider`, in the order they were added.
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

    /// Adds a Perihelion account to `provider` and creates its private config home.
    /// An empty `label` becomes `Account N`. The first account of a provider
    /// becomes its active one. The account still has to sign in.
    pub fn add_provider_account(&self, provider: &str, label: &str) -> Result<ProviderAccount> {
        self.add_account_impl(provider, label, false)
    }

    pub fn add_pending_supported_profile(&self, provider: &str) -> Result<ProviderAccount> {
        if !supported_named_provider(provider) {
            return Err(Error::Invalid(
                "This provider does not use the guided account flow.".into(),
            ));
        }
        self.add_account_impl(provider, "", true)
    }

    fn add_account_impl(
        &self,
        provider: &str,
        label: &str,
        pending: bool,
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
        perihelion_acp::prepare_profile(provider, &dir, perihelion_acp::AuthMode::OfficialCli)
            .map_err(|e| Error::io(format!("creating {}", dir.display()), e))?;
        book.accounts.push(account.clone());
        if pending {
            book.pending_supported.push(ActiveAccount {
                provider_id: provider.into(),
                account_id: account.id.clone(),
            });
        } else if book.active_id(provider).is_none() {
            book.set_active(provider, Some(&account.id));
        }
        self.save_account_book(&book)?;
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
        self.remove_account_with_fallback(provider, id, None)
    }

    fn remove_account_with_fallback(
        &self,
        provider: &str,
        id: &str,
        preferred: Option<&[String]>,
    ) -> Result<()> {
        let _write = self.account_write();
        let mut book = self.account_book()?;
        let account = book
            .find(provider, id)
            .cloned()
            .ok_or_else(|| Error::not_found("account", id))?;
        let dir = self.provider_account_dir(&account)?;
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io(format!("removing {}", dir.display()), e));
            }
            _ => {}
        }
        // After the folder, which must not leave an account without its
        // settings, and before the account: a secret that stays keeps it.
        let _locks =
            self.forget_account_settings(&perihelion_core::provider_scope(provider, Some(id)))?;
        book.accounts
            .retain(|a| !(a.provider_id == provider && a.id == id));
        book.pending_supported
            .retain(|entry| !(entry.provider_id == provider && entry.account_id == id));
        book.observed_supported
            .retain(|entry| !(entry.provider_id == provider && entry.account_id == id));
        if book.active_id(provider).is_none() {
            let next = match preferred {
                Some(preferred) => preferred
                    .iter()
                    .find(|id| {
                        book.find(provider, id).is_some()
                            && !book.pending_supported.iter().any(|pending| {
                                pending.provider_id == provider && pending.account_id == **id
                            })
                    })
                    .cloned(),
                None => book
                    .accounts
                    .iter()
                    .find(|a| a.provider_id == provider)
                    .map(|a| a.id.clone()),
            };
            book.set_active(provider, next.as_deref());
        }
        self.save_account_book(&book)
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

    #[cfg(unix)]
    #[test]
    fn quota_read_cannot_launch_during_a_named_disconnect() {
        use std::os::unix::fs::PermissionsExt as _;

        let (temp, engine) = engine();
        engine
            .update_usage_settings(|usage| {
                usage.access.insert("codex".into(), true);
            })
            .unwrap();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        let other = engine.add_provider_account("codex", "Other").unwrap();
        let cli = temp.path().join("dummy-codex");
        let called = temp.path().join("called");
        std::fs::write(
            &cli,
            format!("#!/bin/sh\n: > '{}'\nexit 1\n", called.display()),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();

        let disconnect = engine.reserve_disconnect("codex", &work.id).unwrap();
        let _ = engine.provider_usage("codex", Some(&work.id), &cli);
        assert!(!called.exists(), "disconnect must prevent CLI startup");
        let _ = engine.provider_usage("codex", Some(&other.id), &cli);
        assert!(called.exists(), "the sibling profile remains available");
        std::fs::remove_file(&called).unwrap();
        drop(disconnect);
        let _ = engine.provider_usage("codex", Some(&work.id), &cli);
        assert!(called.exists(), "dropping the reservation unblocks reads");
        assert!(!engine.provider_profile_busy("codex", &work.id).unwrap());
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
                    .disconnect_supported_profile(provider, &first.id, Some(&fake), &[])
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
                .disconnect_supported_profile(provider, &first.id, Some(&fake), &[])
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
    fn a_removal_that_failed_after_the_folder_went_can_be_done_again() {
        let dir = tempfile::tempdir().unwrap();
        // The fake secret store.
        let engine = Engine::in_memory(dir.path()).unwrap();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        let scope = perihelion_core::provider_scope("codex", Some(&work.id));
        let secret = |value: &str| crate::EnvVar {
            name: "KEY".into(),
            value: value.into(),
            sensitive: true,
            ..crate::EnvVar::default()
        };
        let refused = vec![secret(crate::secrets::FAIL_DELETE)];
        engine.set_provider_env(&scope, refused).unwrap();
        assert!(engine.remove_provider_account("codex", &work.id).is_err());
        assert!(!engine.provider_account_dir(&work).unwrap().exists());
        // The Keychain still refuses, so the account stays; no CLI is asked.
        let again = || engine.disconnect_supported_profile("codex", &work.id, None, &[]);
        let error = again().unwrap_err().to_string();
        assert!(!error.contains("directory"), "{error}");
        assert_eq!(engine.provider_accounts("codex").unwrap().len(), 1);
        engine.allow_fake_secret_deletes();
        assert!(!again().unwrap(), "no folder, so no sign-out ran");
        assert!(engine.provider_accounts("codex").unwrap().is_empty());
    }

    #[test]
    fn newly_added_supported_profiles_stay_out_of_the_picker_until_scoped_confirmation() {
        let (_d, engine) = engine();
        let legacy = engine
            .add_provider_account("antigravity", "Existing")
            .unwrap();
        let old_agt = engine
            .workspace_agents()
            .into_iter()
            .find(|c| c.provider == "antigravity" && c.account_id() == Some(&legacy.id))
            .unwrap();
        let codex = engine.add_pending_supported_profile("codex").unwrap();
        let claude = engine.add_pending_supported_profile("claude-code").unwrap();
        assert!(engine.active_provider_account("codex").unwrap().is_none());
        assert!(
            engine
                .active_provider_account("claude-code")
                .unwrap()
                .is_none()
        );
        assert!(
            !engine
                .workspace_agents()
                .iter()
                .any(|c| c.account_id() == Some(&codex.id) || c.account_id() == Some(&claude.id))
        );
        assert!(
            engine
                .confirm_supported_profile("codex", &codex.id)
                .unwrap()
        );
        assert!(
            !engine
                .confirm_supported_profile("codex", &codex.id)
                .unwrap()
        );
        assert!(
            engine
                .workspace_agents()
                .iter()
                .any(|c| c.account_id() == Some(&codex.id))
        );
        assert!(
            engine
                .supported_profile_pending("claude-code", &claude.id)
                .unwrap()
        );
        assert_eq!(
            engine
                .active_provider_account("antigravity")
                .unwrap()
                .as_ref(),
            Some(&legacy)
        );
        let new_agt = engine
            .workspace_agents()
            .into_iter()
            .find(|c| c.provider == "antigravity" && c.account_id() == Some(&legacy.id))
            .unwrap();
        assert_eq!(old_agt, new_agt);
        assert_eq!(
            engine.validated_account_launch(&new_agt).unwrap(),
            old_agt.launch
        );
        assert!(engine.use_agent_profile(&new_agt).unwrap().is_none());
        assert!(
            engine
                .preflight_supported_prompt(&new_agt)
                .unwrap()
                .is_none()
        );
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
    fn agents_run_on_the_active_perihelion_account() {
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
        assert!(err.to_string().contains("Perihelion account"), "{err}");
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
            let profile = perihelion_acp::Profile {
                dir: Some(&dir),
                mode: perihelion_acp::AuthMode::OfficialCli,
            };
            let login =
                perihelion_acp::login_command("codex", Path::new("codex"), &profile).unwrap();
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

    #[test]
    fn a_save_that_waits_for_a_removal_leaves_nothing_behind() {
        for _ in 0..20 {
            let (_temp, engine) = engine();
            let work = engine.add_provider_account("codex", "Work").unwrap();
            let scope = perihelion_core::provider_scope("codex", Some(&work.id));
            let var = crate::EnvVar {
                name: "KEY".into(),
                value: "secret".into(),
                sensitive: true,
                ..crate::EnvVar::default()
            };
            let (other, key) = (engine.clone(), scope.clone());
            let (started, saving) = std::sync::mpsc::channel();
            let writer = std::thread::spawn(move || {
                // Saves until the account is gone.
                while other.set_provider_env(&key, vec![var.clone()]).is_ok() {
                    let _ = started.send(());
                }
            });
            saving.recv().unwrap();
            engine.remove_provider_account("codex", &work.id).unwrap();
            writer.join().unwrap();
            assert!(!engine.settings().unwrap().provider_env.contains_key(&scope));
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_account_whose_folder_stays_keeps_its_settings() {
        use std::os::unix::fs::PermissionsExt as _;

        let (_temp, engine) = engine();
        let work = engine.add_provider_account("codex", "Work").unwrap();
        let scope = perihelion_core::provider_scope("codex", Some(&work.id));
        engine.set_instance_name(&scope, "Kept").unwrap();
        let dir = engine.provider_account_dir(&work).unwrap();
        let parent = dir.parent().unwrap();
        let mode = |mode| std::fs::set_permissions(parent, std::fs::Permissions::from_mode(mode));
        mode(0o500).unwrap();
        let removed = engine.remove_provider_account("codex", &work.id);
        mode(0o700).unwrap();
        assert!(removed.is_err());
        assert_eq!(engine.settings().unwrap().name_of(&scope), Some("Kept"));
    }
}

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
        if book.active_id(provider).is_none() {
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
        book.accounts
            .retain(|a| !(a.provider_id == provider && a.id == id));
        if book.active_id(provider).is_none() {
            let next = book
                .accounts
                .iter()
                .find(|a| a.provider_id == provider)
                .map(|a| a.id.clone());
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

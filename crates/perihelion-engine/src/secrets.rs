//! Named values for agents and MCP servers, and the secret ones among them.
//!
//! A sensitive value lives in the macOS Keychain and nowhere else: the
//! settings keep its name with an empty value, so it never reaches the
//! database, a log, an export or a command line.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

#[cfg(target_os = "macos")]
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

#[cfg(target_os = "macos")]
const SERVICE: &str = "Perihelion secrets";
/// Where values saved when the app was called Tempa are: read and deleted, never written.
#[cfg(target_os = "macos")]
const OLD_SERVICE: &str = "Tempa secrets";
/// `errSecItemNotFound`.
#[cfg(target_os = "macos")]
const NOT_FOUND: i32 = -25300;

/// An environment variable or HTTP header.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Wire")]
pub struct EnvVar {
    pub name: String,
    /// Empty in the saved settings when `sensitive`.
    pub value: String,
    pub sensitive: bool,
    /// Which secret-store entry holds a sensitive value: every write makes a
    /// new one, so the saved row never points at a value it was not saved
    /// with. Empty on rows saved before, whose entry is named by the row alone.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stored: String,
    /// Set by the form on a row it shows with a saved, hidden value: the blank
    /// `value` means "keep it". Without this a blank value is refused.
    #[serde(skip)]
    pub keep_saved: bool,
}

/// Settings saved before values could be sensitive hold `[name, value]` pairs.
#[derive(Deserialize)]
#[serde(untagged)]
enum Wire {
    Pair(String, String),
    Var {
        name: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        sensitive: bool,
        #[serde(default)]
        stored: String,
    },
}

impl From<Wire> for EnvVar {
    fn from(wire: Wire) -> Self {
        match wire {
            Wire::Pair(name, value) => Self {
                name,
                value,
                sensitive: false,
                stored: String::new(),
                keep_saved: false,
            },
            Wire::Var {
                name,
                value,
                sensitive,
                stored,
            } => Self {
                name,
                value,
                sensitive,
                stored,
                keep_saved: false,
            },
        }
    }
}

impl std::fmt::Debug for EnvVar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = if self.sensitive {
            "<sensitive>"
        } else {
            &self.value
        };
        write!(f, "{}={value}", self.name)
    }
}

/// Where sensitive values are kept.
pub(crate) enum Secrets {
    Keychain,
    /// For the in-memory engine; gone with the process.
    Memory(Mutex<HashMap<String, String>>),
}

impl Secrets {
    /// The Keychain, but not for a data folder in the system's temporary folder,
    /// which only tests and trial runs have: their values would stay in the user's
    /// Keychain after the folder is gone. The app and its helper processes then
    /// share none. `TMPDIR` is not asked: it can name a folder above the real data.
    pub(crate) fn for_data(data_dir: &Path) -> Self {
        // On macOS both are links into `/private`; a folder that is not there yet
        // is asked by its name.
        let temporary = ["/tmp", "/var/folders"].iter().any(|temporary| {
            match (data_dir.canonicalize(), Path::new(temporary).canonicalize()) {
                (Ok(data), Ok(temporary)) => data.starts_with(temporary),
                _ => data_dir.starts_with(temporary),
            }
        });
        if temporary {
            Self::Memory(Mutex::default())
        } else {
            Self::Keychain
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set(&self, account: &str, value: &str) -> std::result::Result<(), String> {
        match self {
            Self::Keychain => {
                set_generic_password(SERVICE, account, value.as_bytes()).map_err(|e| e.to_string())
            }
            Self::Memory(map) => fake_set(map, account, value),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn get(&self, account: &str) -> std::result::Result<Option<String>, String> {
        match self {
            Self::Keychain => {
                let read = |service| match get_generic_password(service, account) {
                    Ok(bytes) => String::from_utf8(bytes)
                        .map(Some)
                        .map_err(|_| "the saved value is not text".to_owned()),
                    Err(e) if e.code() == NOT_FOUND => Ok(None),
                    Err(e) => Err(e.to_string()),
                };
                match read(SERVICE)? {
                    None => read(OLD_SERVICE),
                    found => Ok(found),
                }
            }
            Self::Memory(map) => Ok(lock(map).get(account).cloned()),
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn delete(&self, account: &str) -> std::result::Result<(), String> {
        match self {
            Self::Keychain => {
                for service in [OLD_SERVICE, SERVICE] {
                    match delete_generic_password(service, account) {
                        Err(e) if e.code() != NOT_FOUND => return Err(e.to_string()),
                        _ => {}
                    }
                }
                Ok(())
            }
            Self::Memory(map) => fake_delete(map, account),
        }
    }

    // Without a system secret store a sensitive value is refused rather than
    // written to a file.
    #[cfg(not(target_os = "macos"))]
    pub(crate) fn set(&self, account: &str, value: &str) -> std::result::Result<(), String> {
        match self {
            Self::Keychain => Err("sensitive values need the macOS Keychain".to_owned()),
            Self::Memory(map) => fake_set(map, account, value),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn get(&self, account: &str) -> std::result::Result<Option<String>, String> {
        match self {
            Self::Keychain => Ok(None),
            Self::Memory(map) => Ok(lock(map).get(account).cloned()),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn delete(&self, account: &str) -> std::result::Result<(), String> {
        match self {
            Self::Keychain => Ok(()),
            Self::Memory(map) => fake_delete(map, account),
        }
    }
}

fn fake_delete(
    map: &Mutex<HashMap<String, String>>,
    account: &str,
) -> std::result::Result<(), String> {
    #[cfg(test)]
    if lock(map).get(account).is_some_and(|v| v == FAIL_DELETE) {
        return Err("the fake store refused".to_owned());
    }
    lock(map).remove(account);
    Ok(())
}

/// A value the fake store won't delete.
#[cfg(test)]
pub(crate) const FAIL_DELETE: &str = "fail-this-delete";

fn fake_set(
    map: &Mutex<HashMap<String, String>>,
    account: &str,
    value: &str,
) -> std::result::Result<(), String> {
    #[cfg(test)]
    if value == tests::FAIL_WRITE {
        return Err("the fake store refused".to_owned());
    }
    #[cfg(test)]
    tests::DURING_WRITE.with_borrow(|during| {
        if let Some(flag) = during {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    lock(map).insert(account.to_owned(), value.to_owned());
    Ok(())
}

fn lock(
    map: &Mutex<HashMap<String, String>>,
) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
    map.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a list of values is used as, which decides the names it allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VarKind {
    Env,
    Header,
}

fn check(kind: VarKind, vars: &mut [EnvVar]) -> Result<()> {
    let mut seen = HashSet::new();
    for var in vars {
        var.name = var.name.trim().to_owned();
        let name = &var.name;
        let valid = match kind {
            VarKind::Env => !name.is_empty() && !name.contains(['=', '\0']),
            VarKind::Header => {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            }
        };
        if !valid {
            return Err(Error::Invalid(format!("`{name}` is not a valid name.")));
        }
        let forbidden: &[char] = match kind {
            VarKind::Env => &['\0'],
            VarKind::Header => &['\0', '\r', '\n'],
        };
        if var.value.contains(forbidden) {
            return Err(Error::Invalid(format!(
                "The value of {name} has characters that can't be sent."
            )));
        }
        let key = match kind {
            VarKind::Env => name.clone(),
            VarKind::Header => name.to_ascii_lowercase(),
        };
        if !seen.insert(key) {
            return Err(Error::Invalid(format!("{name} is listed twice.")));
        }
    }
    Ok(())
}

impl Engine {
    fn secret_account(&self, scope: &str, var: &EnvVar) -> String {
        let dir = self.inner.data_dir.display();
        match var.stored.as_str() {
            "" => format!("{dir}:{scope}/{}", var.name),
            // No name holds `=`, so this can't be another row's entry.
            stored => format!("{dir}:{scope}/{}={stored}", var.name),
        }
    }

    /// Held from writing secrets until the rows naming them are saved and the
    /// replaced ones deleted.
    pub(crate) fn secrets_write(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .secret_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Checks `vars`, writes the sensitive values to new secret-store entries
    /// and returns the rows as they may be saved. A sensitive row with an empty
    /// value and `keep_saved` keeps the entry saved for that name before. Then
    /// call [`Engine::drop_secrets`]: `(old, new)` once the rows are saved,
    /// `(new, old)` when saving them failed.
    pub(crate) fn store_vars(
        &self,
        scope: &str,
        kind: VarKind,
        old: &[EnvVar],
        mut vars: Vec<EnvVar>,
    ) -> Result<Vec<EnvVar>> {
        check(kind, &mut vars)?;
        let kept = |name: &str| old.iter().any(|o| o.sensitive && o.name == name);
        // Refuse everything before writing anything.
        for var in &vars {
            let blank_is_fine = if var.sensitive {
                var.keep_saved && kept(&var.name)
            } else {
                // A saved secret is not turned into an empty plain value.
                !kept(&var.name)
            };
            if var.value.is_empty() && !blank_is_fine {
                return Err(Error::Invalid(format!("Enter a value for {}.", var.name)));
            }
        }
        for ix in 0..vars.len() {
            let var = &mut vars[ix];
            var.keep_saved = false;
            var.stored.clear();
            if !var.sensitive {
                continue;
            }
            if var.value.is_empty() {
                if let Some(saved) = old.iter().find(|o| o.sensitive && o.name == var.name) {
                    var.stored.clone_from(&saved.stored);
                }
                continue;
            }
            var.stored = uuid::Uuid::now_v7().simple().to_string();
            let written = self
                .inner
                .secrets
                .set(&self.secret_account(scope, var), &var.value);
            if let Err(e) = written {
                let name = var.name.clone();
                self.drop_secrets(scope, &vars[..ix], old);
                return Err(Error::Invalid(format!("Couldn't save {name}: {e}.")));
            }
            var.value.clear();
        }
        Ok(vars)
    }

    /// After a secret was saved: clears the write-ahead log, so a value that
    /// was plain before does not stay readable there.
    pub(crate) fn forget_old_plain_text(&self, saved: &[EnvVar]) {
        if saved.iter().any(|v| v.sensitive)
            && let Err(error) = self.inner.store.truncate_wal()
        {
            log::warn!("clearing the database log failed: {error}");
        }
    }

    /// Removes the secret-store entries of the sensitive rows in `old` that no
    /// sensitive row in `new` points at.
    pub(crate) fn drop_secrets(&self, scope: &str, old: &[EnvVar], new: &[EnvVar]) {
        let kept: HashSet<String> = new
            .iter()
            .filter(|n| n.sensitive)
            .map(|n| self.secret_account(scope, n))
            .collect();
        for var in old.iter().filter(|o| o.sensitive) {
            let account = self.secret_account(scope, var);
            if !kept.contains(&account)
                && let Err(e) = self.inner.secrets.delete(&account)
            {
                log::warn!("removing a saved secret failed: {e}");
            }
        }
    }

    /// Removes the secret-store entries of the sensitive rows in `vars`, and
    /// says when one stays behind.
    pub(crate) fn delete_secrets(&self, scope: &str, vars: &[EnvVar]) -> Result<()> {
        for var in vars.iter().filter(|v| v.sensitive) {
            self.inner
                .secrets
                .delete(&self.secret_account(scope, var))
                .map_err(|e| {
                    Error::Invalid(format!("Couldn't remove the saved {}: {e}.", var.name))
                })?;
        }
        Ok(())
    }

    /// The `(name, value)` pairs behind `vars`, secrets filled in and
    /// references read. Only for handing to an agent: never save or log the
    /// result.
    pub(crate) fn load_vars(&self, scope: &str, vars: &[EnvVar]) -> Result<Vec<(String, String)>> {
        self.saved_vars(scope, vars)?
            .into_iter()
            .map(|(name, value)| Ok((name, self.resolve_secret(value)?)))
            .collect()
    }

    /// [`Engine::load_vars`] with references left as saved, for copying and
    /// comparing rows.
    pub(crate) fn saved_vars(&self, scope: &str, vars: &[EnvVar]) -> Result<Vec<(String, String)>> {
        vars.iter()
            .map(|var| {
                if !var.sensitive {
                    return Ok((var.name.clone(), var.value.clone()));
                }
                let value = self
                    .inner
                    .secrets
                    .get(&self.secret_account(scope, var))
                    .map_err(|e| Error::Invalid(format!("Couldn't read {}: {e}.", var.name)))?
                    .ok_or_else(|| {
                        Error::Invalid(format!(
                            "{} is marked sensitive but has no saved value. Enter it again in Settings.",
                            var.name
                        ))
                    })?;
                Ok((var.name.clone(), value))
            })
            .collect()
    }
}

/// A secret Perihelion keeps, by name only: no value is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedSecret {
    /// What uses it, such as "MCP server Linear".
    pub owner: String,
    pub name: String,
}

impl Engine {
    /// Every secret value the settings name, for Settings, Secrets.
    pub fn saved_secrets(&self) -> Result<Vec<SavedSecret>> {
        let settings = self.settings()?;
        let mut out = Vec::new();
        let mut add = |owner: &str, vars: &[EnvVar]| {
            out.extend(vars.iter().filter(|v| v.sensitive).map(|v| SavedSecret {
                owner: owner.to_owned(),
                name: v.name.clone(),
            }));
        };
        for (provider, vars) in &settings.provider_env {
            add(&format!("Provider {provider}"), vars);
        }
        for server in &settings.mcp_servers {
            let owner = format!("MCP server {}", server.name);
            add(&owner, &server.env);
            add(&owner, &server.headers);
            if let Some(oauth) = &server.oauth {
                add(&owner, &oauth.client_secret);
            }
        }
        add("GitHub", &settings.github_tokens);
        add("OpenTelemetry export", &settings.otlp.headers);
        for source in &settings.usage.limit_sources {
            add(
                &format!("Usage provider {}", source.name()),
                source.token.as_slice(),
            );
        }
        for generator in &settings.text_generators {
            add(
                &format!("Text generator {}", generator.label),
                &generator.key,
            );
        }
        for service in &settings.voice.services {
            add(
                &format!("Voice service {}", service.kind.label()),
                &service.key,
            );
        }
        // An account is never saved without its key.
        out.extend(self.tracker_accounts()?.into_iter().map(|a| SavedSecret {
            owner: format!("{} issue tracker", a.kind.name()),
            name: a.name,
        }));
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A value the fake store refuses to write.
    pub(crate) const FAIL_WRITE: &str = "fake-store-refuses-this";

    thread_local! {
        /// Raised by this thread's next writes, as a user acting meanwhile would.
        pub(crate) static DURING_WRITE: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
            const { std::cell::RefCell::new(None) };
    }

    impl Engine {
        /// How many entries the fake store holds.
        pub(crate) fn fake_secret_count(&self) -> usize {
            match &self.inner.secrets {
                Secrets::Memory(map) => lock(map).len(),
                Secrets::Keychain => unreachable!("tests use the fake store"),
            }
        }

        /// Lets the fake store delete what it refused to.
        pub(crate) fn allow_fake_secret_deletes(&self) {
            if let Secrets::Memory(map) = &self.inner.secrets {
                lock(map).values_mut().for_each(String::clear);
            }
        }
    }

    fn var(name: &str, value: &str) -> EnvVar {
        EnvVar {
            name: name.into(),
            value: value.into(),
            sensitive: true,
            ..EnvVar::default()
        }
    }

    fn values(engine: &Engine) -> Vec<(String, String)> {
        let rows = engine.settings().unwrap().provider_env["codex"].clone();
        engine.load_vars("env/codex", &rows).unwrap()
    }

    #[test]
    fn a_temporary_data_folder_keeps_its_secrets_out_of_the_keychain() {
        let kept = |path: &str| matches!(Secrets::for_data(Path::new(path)), Secrets::Keychain);
        assert!(!kept("/tmp/trial/Perihelion"));
        assert!(!kept("/var/folders/xx/T/.tmp1/data"));
        assert!(kept(
            "/Users/someone/Library/Application Support/Perihelion"
        ));
        assert!(kept("/home/someone/.local/share/perihelion"));
        assert!(kept("/tmp-not/Perihelion"));
        // Named by way of a temporary folder, but not in one.
        assert!(kept("/tmp/../../usr"));
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        assert!(!kept(dir.path().canonicalize().unwrap().to_str().unwrap()));
    }

    #[test]
    fn a_save_that_fails_half_way_leaves_the_saved_secrets_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine
            .set_provider_env("codex", vec![var("A", "a1"), var("B", "b1")])
            .unwrap();
        let before = values(&engine);

        // The second secret write fails.
        let rows = vec![var("A", "a2"), var("B", FAIL_WRITE)];
        assert!(engine.set_provider_env("codex", rows).is_err());
        assert_eq!(values(&engine), before);
        assert_eq!(engine.fake_secret_count(), 2);

        // The settings write fails.
        let mut broken = var("C", crate::settings::FAIL_SETTINGS_WRITE);
        broken.sensitive = false;
        let rows = vec![var("A", "a2"), var("B", "b2"), broken];
        assert!(engine.set_provider_env("codex", rows).is_err());
        assert_eq!(values(&engine), before);
        assert_eq!(engine.fake_secret_count(), 2);

        // A save that works leaves only the new entries.
        engine
            .set_provider_env("codex", vec![var("A", "a2")])
            .unwrap();
        assert_eq!(values(&engine), [("A".to_owned(), "a2".to_owned())]);
        assert_eq!(engine.fake_secret_count(), 1);
    }

    #[test]
    fn a_row_saved_before_entries_were_named_still_reads_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let mut old = var("A", "");
        let account = engine.secret_account("env/codex", &old);
        assert!(account.ends_with(":env/codex/A"));
        engine.inner.secrets.set(&account, "a1").unwrap();
        engine
            .update_settings(|s| {
                s.provider_env.insert("codex".into(), vec![old.clone()]);
            })
            .unwrap();
        assert_eq!(values(&engine), [("A".to_owned(), "a1".to_owned())]);

        old.keep_saved = true;
        engine.set_provider_env("codex", vec![old.clone()]).unwrap();
        assert_eq!(values(&engine), [("A".to_owned(), "a1".to_owned())]);

        engine
            .set_provider_env("codex", vec![var("A", "a2")])
            .unwrap();
        assert_eq!(values(&engine), [("A".to_owned(), "a2".to_owned())]);
        assert_eq!(engine.fake_secret_count(), 1);
    }

    #[test]
    fn secrets_settings_lists_names_and_never_values() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let mut plain = var("MODE", "fast");
        plain.sensitive = false;
        engine
            .set_provider_env("codex", vec![var("API_KEY", "sk-hidden"), plain])
            .unwrap();
        let listed = engine.saved_secrets().unwrap();
        assert_eq!(
            listed,
            vec![SavedSecret {
                owner: "Provider codex".into(),
                name: "API_KEY".into()
            }]
        );
        assert!(!format!("{listed:?}").contains("sk-hidden"));
    }
}

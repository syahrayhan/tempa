//! Named values for agents and MCP servers, and the secret ones among them.
//!
//! A sensitive value lives in the macOS Keychain and nowhere else: the
//! settings keep its name with an empty value, so it never reaches the
//! database, a log, an export or a command line.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

#[cfg(target_os = "macos")]
const SERVICE: &str = "Tempa secrets";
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
    },
}

impl From<Wire> for EnvVar {
    fn from(wire: Wire) -> Self {
        match wire {
            Wire::Pair(name, value) => Self {
                name,
                value,
                sensitive: false,
                keep_saved: false,
            },
            Wire::Var {
                name,
                value,
                sensitive,
            } => Self {
                name,
                value,
                sensitive,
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
    #[cfg(target_os = "macos")]
    fn set(&self, account: &str, value: &str) -> std::result::Result<(), String> {
        match self {
            Self::Keychain => security_framework::passwords::set_generic_password(
                SERVICE,
                account,
                value.as_bytes(),
            )
            .map_err(|e| e.to_string()),
            Self::Memory(map) => {
                lock(map).insert(account.to_owned(), value.to_owned());
                Ok(())
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn get(&self, account: &str) -> std::result::Result<Option<String>, String> {
        match self {
            Self::Keychain => {
                match security_framework::passwords::get_generic_password(SERVICE, account) {
                    Ok(bytes) => String::from_utf8(bytes)
                        .map(Some)
                        .map_err(|_| "the saved value is not text".to_owned()),
                    Err(e) if e.code() == NOT_FOUND => Ok(None),
                    Err(e) => Err(e.to_string()),
                }
            }
            Self::Memory(map) => Ok(lock(map).get(account).cloned()),
        }
    }

    #[cfg(target_os = "macos")]
    fn delete(&self, account: &str) {
        match self {
            Self::Keychain => {
                if let Err(e) =
                    security_framework::passwords::delete_generic_password(SERVICE, account)
                    && e.code() != NOT_FOUND
                {
                    log::warn!("removing a saved secret failed: {e}");
                }
            }
            Self::Memory(map) => {
                lock(map).remove(account);
            }
        }
    }

    // Without a system secret store a sensitive value is refused rather than
    // written to a file.
    #[cfg(not(target_os = "macos"))]
    fn set(&self, account: &str, value: &str) -> std::result::Result<(), String> {
        match self {
            Self::Keychain => Err("sensitive values need the macOS Keychain".to_owned()),
            Self::Memory(map) => {
                lock(map).insert(account.to_owned(), value.to_owned());
                Ok(())
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn get(&self, account: &str) -> std::result::Result<Option<String>, String> {
        match self {
            Self::Keychain => Ok(None),
            Self::Memory(map) => Ok(lock(map).get(account).cloned()),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn delete(&self, account: &str) {
        if let Self::Memory(map) = self {
            lock(map).remove(account);
        }
    }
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
    fn secret_account(&self, scope: &str, name: &str) -> String {
        format!("{}:{scope}/{name}", self.inner.data_dir.display())
    }

    /// Checks `vars`, writes the sensitive values to the secret store and
    /// returns the rows as they may be saved. A sensitive row with an empty
    /// value and `keep_saved` keeps what was saved for that name before. Call
    /// [`Engine::drop_secrets`] once the rows are saved.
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
        for var in &mut vars {
            var.keep_saved = false;
            if !var.sensitive {
                continue;
            }
            if !var.value.is_empty() {
                self.inner
                    .secrets
                    .set(&self.secret_account(scope, &var.name), &var.value)
                    .map_err(|e| Error::Invalid(format!("Couldn't save {}: {e}.", var.name)))?;
                var.value.clear();
            }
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

    /// Removes the secrets of the sensitive rows in `old` that `new` no
    /// longer has as sensitive rows.
    pub(crate) fn drop_secrets(&self, scope: &str, old: &[EnvVar], new: &[EnvVar]) {
        for var in old.iter().filter(|o| o.sensitive) {
            if !new.iter().any(|n| n.sensitive && n.name == var.name) {
                self.inner
                    .secrets
                    .delete(&self.secret_account(scope, &var.name));
            }
        }
    }

    /// The `(name, value)` pairs behind `vars`, secrets filled in. Only for
    /// handing to an agent: never save or log the result.
    pub(crate) fn load_vars(&self, scope: &str, vars: &[EnvVar]) -> Result<Vec<(String, String)>> {
        vars.iter()
            .map(|var| {
                if !var.sensitive {
                    return Ok((var.name.clone(), var.value.clone()));
                }
                let value = self
                    .inner
                    .secrets
                    .get(&self.secret_account(scope, &var.name))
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

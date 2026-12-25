//! Evidence of already observed sign-in for the consolidated Usage dialog.
//! No picker or probe is started from here.
use super::SettingsView;
use perihelion_acp::AuthStatus;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_AUTH_EPOCH: AtomicU64 = AtomicU64::new(0);

pub(super) struct UsageAuthRevision {
    epoch: u64,
    keys: HashMap<String, u64>,
}

impl Default for UsageAuthRevision {
    fn default() -> Self {
        Self {
            epoch: NEXT_AUTH_EPOCH.fetch_add(1, Ordering::Relaxed),
            keys: HashMap::new(),
        }
    }
}

impl UsageAuthRevision {
    pub(super) fn close(&mut self) {
        *self = Self::default();
    }

    pub(super) fn close_if(&mut self, key: &str) {
        let rev = self.keys.entry(key.to_owned()).or_default();
        *rev = rev.wrapping_add(1);
    }
}

/// An existing signed-in Codex scope and its current auth generation. The path
/// and account ID are internal routing values, never included in the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedCodex {
    pub(crate) account_id: Option<String>,
    pub(crate) cli: PathBuf,
    epoch: u64,
    revision: u64,
}

impl SettingsView {
    /// Reuse only status already held by Settings; don't discover or sign in.
    /// Exclude overrides instead of invoking custom programs on bulk refresh.
    pub(crate) fn overview_codex(&self) -> Vec<VerifiedCodex> {
        let overridden = |account: Option<&str>| {
            let scope = perihelion_core::provider_scope("codex", account);
            self.settings
                .override_of(&scope)
                .is_some_and(|o| o.binary_path.is_some() || !o.extra_args.is_empty())
        };
        if self.sign_in_only {
            return Vec::new();
        }
        std::iter::once(None)
            .chain(
                self.accounts
                    .get("codex")
                    .into_iter()
                    .flatten()
                    .map(|a| Some(a.id.as_str())),
            )
            .filter(|account_id| !overridden(*account_id))
            .filter_map(|account_id| {
                let key = account_id.map_or_else(|| "codex".to_owned(), |id| format!("codex/{id}"));
                if self.probing.contains(&key) || self.signing_out.contains(&key) {
                    return None;
                }
                let probe = self.auth.get(&key)?;
                if !matches!(probe.status, AuthStatus::SignedIn { .. }) {
                    return None;
                }
                Some(VerifiedCodex {
                    account_id: account_id.map(str::to_owned),
                    cli: probe.cli.clone()?,
                    epoch: self.usage.epoch,
                    revision: self.usage.keys.get(&key).copied().unwrap_or_default(),
                })
            })
            .collect()
    }
}

#[cfg(all(test, unix))]
impl SettingsView {
    /// As while a probe of the Codex `account` runs, or after it.
    pub(crate) fn fixture_probing(&mut self, account: &str, probing: bool) {
        let key = format!("codex/{account}");
        if probing {
            self.probing.insert(key);
        } else {
            self.probing.remove(&key);
        }
    }

    pub(crate) fn usage_fixture(
        engine: perihelion_engine::Engine,
        cli: PathBuf,
        accounts: &[perihelion_engine::ProviderAccount],
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> Self {
        let mut view = Self::new_unprobed(engine, None, window, cx);
        view.accounts.insert("codex".into(), accounts.to_vec());
        for account in accounts {
            view.auth.insert(
                format!("codex/{}", account.id),
                super::AuthProbe {
                    cli: Some(cli.clone()),
                    status: AuthStatus::SignedIn {
                        detail: Some("do not relay this identity".into()),
                    },
                },
            );
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_generation_is_scoped_and_a_new_settings_view_invalidates_old_sources() {
        let mut auth = UsageAuthRevision::default();
        let epoch = auth.epoch;
        auth.close_if("codex/profile-a");
        assert_eq!(auth.epoch, epoch);
        assert_eq!(auth.keys.get("codex/profile-a"), Some(&1));
        assert!(!auth.keys.contains_key("codex/profile-b"));
        auth.close();
        assert_ne!(auth.epoch, epoch);
        assert!(auth.keys.is_empty());
    }
}

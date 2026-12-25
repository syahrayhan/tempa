//! When an agent CLI may update by itself, as in T3 Code: only when no agent
//! works or waits for approval, only a release that stayed the newest for a day,
//! and a failed update once more a day later.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use perihelion_core::ThreadStatus;
use serde::{Deserialize, Serialize};

use crate::Engine;

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Waiting {
    version: String,
    install_at_ms: i64,
    attempts: u8,
}

/// Kept on disk: an app closed every day never runs for a whole day.
type Releases = BTreeMap<String, Waiting>;

impl Engine {
    fn releases_file(&self) -> PathBuf {
        self.inner.data_dir.join("provider-updates.json")
    }

    fn releases(&self) -> Releases {
        std::fs::read(self.releases_file())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_releases(&self, releases: &Releases) -> bool {
        serde_json::to_vec(releases)
            .is_ok_and(|bytes| std::fs::write(self.releases_file(), bytes).is_ok())
    }

    /// Whether `latest` of `provider` may be installed now. The first sight of
    /// a release starts its day.
    pub fn auto_update_due(&self, provider: &str, latest: &str, now_ms: i64) -> bool {
        let mut releases = self.releases();
        match releases.get(provider) {
            Some(waiting) if waiting.version == latest => {
                now_ms >= waiting.install_at_ms && waiting.attempts < 2
            }
            _ => {
                releases.insert(
                    provider.to_owned(),
                    Waiting {
                        version: latest.to_owned(),
                        install_at_ms: now_ms + DAY_MS,
                        attempts: 0,
                    },
                );
                self.save_releases(&releases);
                false
            }
        }
    }

    /// Counts an automatic install as it starts. `false` when that could not be
    /// written, so that the caller does not try again and again.
    pub fn auto_update_attempted(&self, provider: &str, now_ms: i64) -> bool {
        let mut releases = self.releases();
        let Some(waiting) = releases.get_mut(provider) else {
            return false;
        };
        waiting.attempts = waiting.attempts.saturating_add(1);
        waiting.install_at_ms = now_ms + DAY_MS;
        self.save_releases(&releases)
    }

    /// Whether any chat's agent works or waits for approval, or text is being
    /// written. An unreadable database counts as busy.
    pub fn agents_busy(&self) -> bool {
        if self.inner.writing.load(Ordering::SeqCst) > 0 {
            return true;
        }
        let Ok(projects) = self.projects() else {
            return true;
        };
        projects.iter().any(|project| {
            self.threads(&project.id).map_or(true, |threads| {
                threads.iter().any(|thread| {
                    matches!(
                        thread.status,
                        ThreadStatus::Running | ThreadStatus::NeedsApproval
                    )
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_waits_a_day_and_fails_at_most_twice() {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = Engine::open(data.path()).expect("engine");
        assert!(!engine.agents_busy());
        assert!(!engine.auto_update_due("codex", "2.0.0", 0));
        assert!(!engine.auto_update_due("codex", "2.0.0", DAY_MS - 1));
        assert!(engine.auto_update_due("codex", "2.0.0", DAY_MS));
        assert!(engine.auto_update_attempted("codex", DAY_MS));
        assert!(!engine.auto_update_due("codex", "2.0.0", DAY_MS + 1));
        assert!(engine.auto_update_due("codex", "2.0.0", 2 * DAY_MS));
        assert!(engine.auto_update_attempted("codex", 2 * DAY_MS));
        assert!(!engine.auto_update_due("codex", "2.0.0", 9 * DAY_MS));
        // A newer release starts its own day.
        assert!(!engine.auto_update_due("codex", "2.0.1", 9 * DAY_MS));
        assert!(engine.auto_update_due("codex", "2.0.1", 10 * DAY_MS));
    }
}

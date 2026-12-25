//! What the reader has typed on a pull request and not yet sent: line comments, the review
//! summary, a comment and replies. It is kept per pull request and survives a restart.

use std::collections::BTreeMap;

use perihelion_git::{DraftComment, RepoId};
use serde::{Deserialize, Serialize};

use crate::{Engine, Error, Result};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrDrafts {
    pub comments: Vec<DraftComment>,
    /// The highest id a line comment has had here, so that none is used twice.
    pub last_id: u64,
    /// A review was sent off and no answer about it has been saved.
    pub in_flight: bool,
    pub summary: String,
    pub comment: String,
    /// Replies by thread id.
    pub replies: BTreeMap<String, String>,
}

impl PrDrafts {
    /// The settings key of pull request `number`.
    pub fn key(repository: &RepoId, number: u64) -> String {
        format!(
            "pr.draft.{}/{}#{number}",
            repository.domain, repository.path
        )
    }

    fn is_empty(&self) -> bool {
        !self.in_flight
            && self.comments.is_empty()
            && self.summary.is_empty()
            && self.comment.is_empty()
            && self.replies.values().all(String::is_empty)
    }
}

impl Engine {
    /// The drafts saved under `key`.
    ///
    /// # Errors
    /// When the settings store cannot be read, or what it holds is not drafts.
    pub fn pr_drafts(&self, key: &str) -> Result<PrDrafts> {
        let Some(saved) = self.store().get_setting(key)? else {
            return Ok(PrDrafts::default());
        };
        serde_json::from_str(&saved)
            .map_err(|error| Error::Invalid(format!("unreadable saved draft: {error}")))
    }

    /// Saves `drafts`, and forgets the key when there is nothing left. Saved data that cannot
    /// be read is never overwritten.
    ///
    /// # Errors
    /// When the settings store cannot be read or written, or holds something else.
    pub fn save_pr_drafts(&self, key: &str, drafts: &PrDrafts) -> Result<()> {
        self.pr_drafts(key)?;
        if drafts.is_empty() {
            self.store().delete_setting(key)?;
        } else {
            let text = serde_json::to_string(drafts)
                .map_err(|error| Error::Invalid(format!("unwritable draft: {error}")))?;
            self.store().set_setting(key, &text)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_survive_a_save_and_unreadable_data_is_left_alone() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let repo = RepoId::from_pr_url("https://github.com/o/r/pull/1").unwrap();
        let key = PrDrafts::key(&repo, 1);
        let mut drafts = PrDrafts {
            comments: vec![DraftComment {
                id: 1,
                path: "a.rs".into(),
                line: 3,
                body: "why?".into(),
                head: "abc".into(),
                ..DraftComment::default()
            }],
            last_id: 4,
            summary: "s".into(),
            ..PrDrafts::default()
        };
        engine.save_pr_drafts(&key, &drafts).unwrap();
        assert_eq!(engine.pr_drafts(&key).unwrap(), drafts);
        // An approval on its way has nothing typed, and is still kept.
        drafts = PrDrafts {
            in_flight: true,
            ..PrDrafts::default()
        };
        engine.save_pr_drafts(&key, &drafts).unwrap();
        assert_eq!(engine.pr_drafts(&key).unwrap(), drafts);
        drafts = PrDrafts::default();
        engine.save_pr_drafts(&key, &drafts).unwrap();
        assert_eq!(engine.store().get_setting(&key).unwrap(), None);

        engine
            .store()
            .set_setting(&key, "{\"comments\":7}")
            .unwrap();
        assert!(engine.pr_drafts(&key).is_err());
        drafts.comment = "new".into();
        assert!(engine.save_pr_drafts(&key, &drafts).is_err());
        assert_eq!(
            engine.store().get_setting(&key).unwrap().as_deref(),
            Some("{\"comments\":7}")
        );
    }
}

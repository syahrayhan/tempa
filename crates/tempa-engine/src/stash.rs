//! The prompt stash: what was in the composer, set aside to send later. It stays
//! in the database until the user takes it back or removes it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempa_core::{ItemId, ThreadId, now_ms};

use crate::{Engine, Error, Result, SavedComposerDraft};

/// As T3 Code: the stash never drops one to make room.
pub const STASH_LIMIT: usize = 100;
const PREFIX: &str = "prompt_stash:v1:";

/// One stashed composer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StashedPrompt {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub created_at: i64,
    /// The name of the project it was written in.
    pub project: String,
    /// The chat it was written in: a quoted reply only goes back there.
    pub thread: Option<ThreadId>,
    pub draft: SavedComposerDraft,
    pub files: Vec<StashedFile>,
    /// Chats attached as references, as the desktop app serializes them.
    #[serde(default)]
    pub references: Vec<serde_json::Value>,
}

/// An attached file of a stashed composer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashedFile {
    pub path: PathBuf,
    /// The stash's own copy, in its folder, of a file that may not last.
    pub copy: Option<String>,
}

impl Engine {
    fn stash_dir(&self, id: &str) -> PathBuf {
        self.inner.data_dir.join("stash").join(id)
    }

    /// Every stashed prompt, newest first. One this version can't read stays
    /// where it is and is not listed.
    pub fn stashed_prompts(&self) -> Result<Vec<StashedPrompt>> {
        let mut list: Vec<StashedPrompt> = self
            .inner
            .store
            .settings_with_prefix(PREFIX)?
            .into_iter()
            .filter_map(|(_, value)| {
                serde_json::from_str(&value)
                    .inspect_err(|_| log::warn!("couldn't read a stashed prompt"))
                    .ok()
            })
            .collect();
        list.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
        Ok(list)
    }

    /// Stashes `prompt`, copying each of `files` flagged as one that may not
    /// last. Nothing is written when it fails or the stash is full.
    pub fn stash_prompt(
        &self,
        mut prompt: StashedPrompt,
        files: Vec<(PathBuf, bool)>,
    ) -> Result<StashedPrompt> {
        if self.inner.store.settings_with_prefix(PREFIX)?.len() >= STASH_LIMIT {
            return Err(Error::Invalid(format!(
                "The stash holds {STASH_LIMIT} prompts. Restore or remove one to make room."
            )));
        }
        prompt.id = ItemId::generate().to_string();
        prompt.created_at = now_ms();
        let dir = self.stash_dir(&prompt.id);
        let written = copy_files(&dir, files).and_then(|files| {
            prompt.files = files;
            let value = serde_json::to_string(&prompt)
                .map_err(|error| Error::Invalid(error.to_string()))?;
            self.inner
                .store
                .set_setting(&format!("{PREFIX}{}", prompt.id), &value)?;
            Ok(())
        });
        if let Err(error) = written {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(error);
        }
        Ok(prompt)
    }

    /// Puts back the files of `prompt` that have gone from where they were.
    pub fn restore_stash_files(&self, prompt: &StashedPrompt) -> Result<()> {
        let dir = self.stash_dir(&prompt.id);
        for file in &prompt.files {
            let Some(copy) = &file.copy else { continue };
            if file.path.exists() {
                continue;
            }
            let failed = |error| Error::io(format!("restoring {}", file.path.display()), error);
            if let Some(parent) = file.path.parent() {
                std::fs::create_dir_all(parent).map_err(failed)?;
            }
            std::fs::copy(dir.join(copy), &file.path).map_err(failed)?;
        }
        Ok(())
    }

    /// Removes one stashed prompt and the copies it kept.
    pub fn remove_stashed_prompt(&self, prompt: &StashedPrompt) -> Result<()> {
        self.inner
            .store
            .delete_setting(&format!("{PREFIX}{}", prompt.id))?;
        // The id names a folder: never one outside the stash's.
        if !prompt.id.is_empty()
            && prompt
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            let _ = std::fs::remove_dir_all(self.stash_dir(&prompt.id));
        }
        Ok(())
    }
}

fn copy_files(dir: &Path, files: Vec<(PathBuf, bool)>) -> Result<Vec<StashedFile>> {
    files
        .into_iter()
        .enumerate()
        .map(|(ix, (path, keep))| {
            // A folder is attached as its path; a file already gone has nothing to copy.
            let copy = (keep && path.is_file()).then(|| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                format!("{ix}-{name}")
            });
            if let Some(copy) = &copy {
                std::fs::create_dir_all(dir)
                    .and_then(|()| std::fs::copy(&path, dir.join(copy)))
                    .map_err(|error| Error::io(format!("copying {}", path.display()), error))?;
            }
            Ok(StashedFile { path, copy })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> StashedPrompt {
        StashedPrompt {
            draft: SavedComposerDraft {
                text: text.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_stash_keeps_its_own_copy_until_it_is_removed() {
        let data = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("pasted.txt");
        std::fs::write(&file, "kept").unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let stashed = engine
            .stash_prompt(text("later"), vec![(file.clone(), true)])
            .unwrap();
        std::fs::remove_file(&file).unwrap();
        drop(engine);

        let engine = Engine::open(data.path()).unwrap();
        assert_eq!(
            engine.stashed_prompts().unwrap(),
            std::slice::from_ref(&stashed)
        );
        engine.restore_stash_files(&stashed).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
        engine.remove_stashed_prompt(&stashed).unwrap();
        assert!(engine.stashed_prompts().unwrap().is_empty());
        assert!(!data.path().join("stash").join(&stashed.id).exists());
        assert!(file.exists(), "the restored file stays with the composer");
    }

    #[test]
    fn a_full_stash_takes_nothing() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        for n in 0..STASH_LIMIT {
            engine
                .stash_prompt(text(&n.to_string()), Vec::new())
                .unwrap();
        }
        let error = engine
            .stash_prompt(text("one more"), Vec::new())
            .unwrap_err();
        assert!(error.to_string().contains("The stash holds 100"));
        assert_eq!(engine.stashed_prompts().unwrap().len(), STASH_LIMIT);
    }
}

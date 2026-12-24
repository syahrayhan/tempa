//! What the user keeps about a project besides its folder: whether it is
//! pinned or archived. Stored as one setting per project.

use serde::{Deserialize, Serialize};
use tempa_core::ProjectId;

use crate::engine::Engine;
use crate::error::{Error, Result};

/// The user's choices about one project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectMeta {
    /// Listed before the other projects.
    pub pinned: bool,
    /// Out of the project pickers. Its chats and files stay.
    pub archived: bool,
}

fn settings_key(project_id: &ProjectId) -> String {
    format!("project_meta.{}", project_id.as_str())
}

impl Engine {
    /// The project's choices; the defaults when none were made.
    pub fn project_meta(&self, project_id: &ProjectId) -> Result<ProjectMeta> {
        let Some(json) = self.inner.store.get_setting(&settings_key(project_id))? else {
            return Ok(ProjectMeta::default());
        };
        serde_json::from_str(&json)
            .map_err(|e| Error::Invalid(format!("settings of project {project_id}: {e}")))
    }

    fn update_project_meta(
        &self,
        project_id: &ProjectId,
        change: impl FnOnce(&mut ProjectMeta),
    ) -> Result<()> {
        self.project_of(project_id)?;
        let before = self.project_meta(project_id)?;
        let mut meta = before.clone();
        change(&mut meta);
        if meta == before {
            return Ok(());
        }
        let json = serde_json::to_string(&meta)
            .map_err(|e| Error::Invalid(format!("project settings: {e}")))?;
        Ok(self
            .inner
            .store
            .set_setting(&settings_key(project_id), &json)?)
    }

    pub fn set_project_pinned(&self, project_id: &ProjectId, pinned: bool) -> Result<()> {
        self.update_project_meta(project_id, |meta| meta.pinned = pinned)
    }

    pub fn set_project_archived(&self, project_id: &ProjectId, archived: bool) -> Result<()> {
        self.update_project_meta(project_id, |meta| meta.archived = archived)
    }

    /// Drops what is kept about a project that left Tempa.
    pub(crate) fn forget_project_meta(&self, project_id: &ProjectId) -> Result<()> {
        self.inner.store.delete_setting(&settings_key(project_id))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_and_archive_last_until_the_folder_is_added_again() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let id = engine.add_project(folder.path()).unwrap().id;
        assert_eq!(engine.project_meta(&id).unwrap(), ProjectMeta::default());

        engine.set_project_pinned(&id, true).unwrap();
        engine.set_project_archived(&id, true).unwrap();
        let meta = engine.project_meta(&id).unwrap();
        assert!(meta.pinned && meta.archived);

        assert_eq!(engine.add_project(folder.path()).unwrap().id, id);
        let meta = engine.project_meta(&id).unwrap();
        assert!(meta.pinned && !meta.archived);

        engine.remove_project(&id).unwrap();
        assert!(engine.set_project_pinned(&id, true).is_err());
        assert_eq!(engine.project_meta(&id).unwrap(), ProjectMeta::default());
    }
}

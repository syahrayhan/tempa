//! How a repository's pull requests are merged: as the project or Settings say, else as
//! picked last.

use perihelion_git::{MergeMethod, PrHost, RepoId};

use std::path::Path;

use crate::{Engine, Result};

fn key(repository: &RepoId) -> String {
    format!("pr.merge_method.{}/{}", repository.domain, repository.path)
}

const NAMES: [(MergeMethod, &str); 4] = [
    (MergeMethod::Merge, "merge"),
    (MergeMethod::Squash, "squash"),
    (MergeMethod::Rebase, "rebase"),
    (MergeMethod::FastForward, "fast-forward"),
];

/// The stored name of a configured method; "" for anything else.
pub(crate) fn merge_method_name(value: &str) -> &'static str {
    ["merge", "squash", "rebase"]
        .into_iter()
        .find(|name| *name == value)
        .unwrap_or_default()
}

/// `picked` when the repository allows it. Otherwise squash on GitHub and the project's own
/// method on GitLab, as before there was a choice.
pub fn choose_merge_method(
    allowed: &[MergeMethod],
    picked: Option<MergeMethod>,
    host: PrHost,
) -> Option<MergeMethod> {
    let usual = (host == PrHost::GitHub).then_some(MergeMethod::Squash);
    [picked, usual]
        .into_iter()
        .flatten()
        .find(|method| allowed.contains(method))
        .or_else(|| allowed.first().copied())
}

impl Engine {
    /// The method picked last for `repository`.
    ///
    /// # Errors
    /// When the settings store cannot be read.
    pub fn pr_merge_method(&self, repository: &RepoId) -> Result<Option<MergeMethod>> {
        let value = self.store().get_setting(&key(repository))?;
        Ok(NAMES
            .iter()
            .find(|(_, name)| value.as_deref() == Some(*name))
            .map(|(method, _)| *method))
    }

    /// The method a pull request seen from `dir` starts with, as in T3 Code: the
    /// project's, else the one of Settings, else the one picked last for
    /// `repository`; the first of them `allowed`. `None` leaves it to the host.
    ///
    /// # Errors
    /// When the settings store cannot be read.
    pub fn preferred_merge_method(
        &self,
        dir: &Path,
        repository: &RepoId,
        allowed: &[MergeMethod],
    ) -> Result<Option<MergeMethod>> {
        let named = |value: &str| {
            NAMES
                .iter()
                .find(|(_, name)| *name == value)
                .map(|(method, _)| *method)
        };
        let project = match self.project_of_folder(dir)? {
            Some(id) => self.project_defaults(&id)?.merge_method,
            None => None,
        };
        // A project's choice stands in for Settings', also "Last selected".
        let configured = match project {
            Some(value) => value,
            None => self.settings()?.merge_method,
        };
        Ok([named(&configured), self.pr_merge_method(repository)?]
            .into_iter()
            .flatten()
            .find(|method| allowed.contains(method)))
    }

    /// The project `dir` belongs to: its own folder or a chat's worktree.
    fn project_of_folder(&self, dir: &Path) -> Result<Option<perihelion_core::ProjectId>> {
        for project in self.projects()? {
            let is = |folder: &str| Path::new(folder) == dir;
            if is(&project.root_path)
                || self
                    .threads(&project.id)?
                    .iter()
                    .any(|t| t.worktree_path.as_deref().is_some_and(is))
            {
                return Ok(Some(project.id));
            }
        }
        Ok(None)
    }

    /// # Errors
    /// When the settings store cannot be written.
    pub fn set_pr_merge_method(&self, repository: &RepoId, method: MergeMethod) -> Result<()> {
        if let Some((_, name)) = NAMES.iter().find(|(m, _)| *m == method) {
            self.store().set_setting(&key(repository), name)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_pick_wins_while_it_is_allowed() {
        use MergeMethod::*;
        let all = [Merge, Squash, Rebase];
        let choose = |picked, host| choose_merge_method(&all, picked, host);
        assert_eq!(choose(Some(Rebase), PrHost::GitHub), Some(Rebase));
        assert_eq!(choose(None, PrHost::GitHub), Some(Squash));
        assert_eq!(choose(None, PrHost::GitLab), Some(Merge));
        assert_eq!(
            choose_merge_method(&[Merge], Some(Squash), PrHost::GitHub),
            Some(Merge)
        );
        assert_eq!(choose_merge_method(&[], Some(Squash), PrHost::GitHub), None);

        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let repo = RepoId::from_pr_url("https://github.com/o/r/pull/1").unwrap();
        assert_eq!(engine.pr_merge_method(&repo).unwrap(), None);
        engine.set_pr_merge_method(&repo, Rebase).unwrap();
        assert_eq!(engine.pr_merge_method(&repo).unwrap(), Some(Rebase));
    }

    #[test]
    fn a_pull_request_starts_with_the_projects_method_then_settings_then_the_last_pick() {
        use MergeMethod::*;
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(dir.path()).unwrap();
        let root = Path::new(&project.root_path);
        let repo = RepoId::from_pr_url("https://github.com/o/r/pull/1").unwrap();
        let start =
            |allowed: &[MergeMethod]| engine.preferred_merge_method(root, &repo, allowed).unwrap();
        let all = [Merge, Squash, Rebase];
        assert_eq!(start(&all), None);
        engine
            .update_settings(|s| s.merge_method = "merge".into())
            .unwrap();
        assert_eq!(start(&all), Some(Merge));
        let own = |method: &str| crate::ProjectDefaults {
            merge_method: Some(method.into()),
            ..Default::default()
        };
        engine
            .save_project_defaults(&project.id, &own("rebase"))
            .unwrap();
        assert_eq!(start(&all), Some(Rebase));
        // The project says "Last selected": Settings' method does not apply.
        engine.save_project_defaults(&project.id, &own("")).unwrap();
        assert_eq!(start(&all), None);
        engine
            .save_project_defaults(&project.id, &own("rebase"))
            .unwrap();
        engine.set_pr_merge_method(&repo, Squash).unwrap();
        assert_eq!(start(&all), Some(Rebase));
        assert_eq!(start(&[Squash]), Some(Squash));
        assert_eq!(start(&[Merge]), None);
        engine.save_project_defaults(&project.id, &own("")).unwrap();
        assert_eq!(start(&all), Some(Squash));
    }
}

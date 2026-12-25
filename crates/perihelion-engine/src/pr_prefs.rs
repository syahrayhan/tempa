//! How a repository's pull requests are merged, as picked last.

use perihelion_git::{MergeMethod, PrHost, RepoId};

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
}

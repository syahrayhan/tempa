//! The seam for the hosts that are read and written through their REST API. GitHub and GitLab
//! stay with `gh` and `glab` in their own code; every public call asks [`forge`] first.

use std::path::Path;
use std::sync::{PoisonError, RwLock};

use crate::issues::{IssueAction, IssueChoices, IssueDetail, IssueFilter, IssueInfo, IssueState};
use crate::pr::{PrHost, PullRequestInfo};
use crate::pr_actions::PrAction;
use crate::pr_activity::PrActivity;
use crate::pr_detail::{PrDetail, PrLabel, RepoId};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::ReviewSubmission;
use crate::reactions::IssueReactions;
use crate::{Error, NewIssue, Result};

/// What Settings say about the source hosts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceHosts {
    /// Hosts switched off: their remotes are read as no host at all.
    pub off: Vec<PrHost>,
}

static HOSTS: RwLock<Option<SourceHosts>> = RwLock::new(None);

/// Replaces what the host calls read, and forgets the logins found so far. Until this is
/// called no program is asked who it is signed in to, so a server is only known by its name.
pub fn set_source_hosts(hosts: Option<SourceHosts>) {
    *HOSTS.write().unwrap_or_else(PoisonError::into_inner) = hosts;
    crate::forgejo::forget_logins();
}

/// What [`set_source_hosts`] was given.
pub(crate) fn source_hosts() -> Option<SourceHosts> {
    HOSTS.read().unwrap_or_else(PoisonError::into_inner).clone()
}

pub(crate) fn is_off(host: PrHost) -> bool {
    source_hosts().is_some_and(|hosts| hosts.off.contains(&host))
}

/// The host of a server whose name says nothing, by the sign-ins that name it.
pub(crate) fn host_of_server(domain: &str) -> Option<PrHost> {
    source_hosts()?;
    crate::forgejo::knows_server(domain).then_some(PrHost::Forgejo)
}

/// A pull request to open.
pub(crate) struct NewPull<'a> {
    /// The repository the branch is in: `repo`, or a fork of it.
    pub from: &'a RepoId,
    pub head: &'a str,
    /// The default branch when `None`.
    pub base: Option<&'a str>,
    pub title: &'a str,
    pub body: &'a str,
    pub draft: bool,
}

/// What a REST host does. `dir` is a checkout, where a host's program runs.
pub(crate) trait Forge: Sync {
    fn default_branch(&self, dir: &Path, repo: &RepoId) -> Result<String>;
    fn branch_pr(&self, dir: &Path, repo: &RepoId, branch: &str)
    -> Result<Option<PullRequestInfo>>;
    fn pr_info(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PullRequestInfo>;
    fn rows(
        &self,
        dir: &Path,
        repo: &RepoId,
        state: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PrRow>>;
    /// Returns the new pull request's address.
    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String>;
    fn detail(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail>;
    fn activity(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity>;
    fn diff(&self, dir: &Path, repo: &RepoId, number: u64, commit: Option<&str>) -> Result<PrDiff>;
    /// Who the host is read and written as.
    fn viewer(&self, dir: &Path, repo: &RepoId) -> Result<String>;
    fn change(&self, dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()>;
    fn review(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        review: &ReviewSubmission,
    ) -> Result<()>;
    fn reply(
        &self,
        _dir: &Path,
        _repo: &RepoId,
        _number: u64,
        _thread: &str,
        _body: &str,
    ) -> Result<()> {
        Err(unsupported(
            "This host cannot answer a conversation on a line.",
        ))
    }
    fn collaborators(&self, dir: &Path, repo: &RepoId) -> Result<(Vec<String>, bool)>;
    fn labels(&self, dir: &Path, repo: &RepoId) -> Result<(Vec<PrLabel>, bool)>;
    /// Of pull request `number`, or of issue `number` when `pull` is not set.
    fn reactions(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        pull: bool,
    ) -> Result<IssueReactions>;
    fn issues(
        &self,
        dir: &Path,
        repo: &RepoId,
        state: IssueState,
        query: &str,
        filter: &IssueFilter,
        limit: usize,
    ) -> Result<Vec<IssueInfo>>;
    fn issue(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<IssueDetail>;
    fn change_issue(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        action: &IssueAction,
    ) -> Result<()>;
    fn create_issue(&self, dir: &Path, repo: &RepoId, issue: &NewIssue) -> Result<IssueInfo>;
    fn issue_choices(&self, dir: &Path, repo: &RepoId) -> Result<IssueChoices>;
}

/// The driver of `host`; `None` for GitHub, GitLab and hosts Perihelion does not read.
pub(crate) fn forge(host: PrHost) -> Option<&'static dyn Forge> {
    match host {
        PrHost::Forgejo => Some(&crate::forgejo::Forgejo),
        _ => None,
    }
}

pub(crate) fn unsupported(why: &str) -> Error {
    Error::InvalidInput(why.to_owned())
}

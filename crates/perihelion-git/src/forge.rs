//! The seam for the hosts that are read and written through their REST API. GitHub and GitLab
//! stay with `gh` and `glab` in their own code; every public call asks [`forge`] first.

use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use crate::issues::{IssueAction, IssueChoices, IssueDetail, IssueFilter, IssueInfo, IssueState};
use crate::pr::run_cli;
use crate::pr::{PrHost, PullRequestInfo};
use crate::pr_actions::PrAction;
use crate::pr_activity::PrActivity;
use crate::pr_detail::{PrDetail, PrLabel, RepoId};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::{Posted, ReviewResult, ReviewSubmission};
use crate::publish::NewRepository;
use crate::reactions::IssueReactions;
use crate::{Error, NewIssue, Result};

/// What Settings say about the source hosts.
#[derive(Clone, Debug, Default)]
pub struct SourceHosts {
    /// Hosts switched off: their remotes are read as no host at all.
    pub off: Vec<PrHost>,
    pub bitbucket: BitbucketAccounts,
    pub tokens: HostTokens,
}

/// Reads the token saved in Settings for a host that has a program of its own besides.
pub type ReadHostToken = Arc<dyn Fn(PrHost) -> std::result::Result<String, String> + Send + Sync>;

#[derive(Clone, Default)]
pub struct HostTokens {
    pub read: Option<ReadHostToken>,
    /// Other addresses for a host's API, which only tests set.
    pub apis: Vec<(PrHost, String)>,
}

impl std::fmt::Debug for HostTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostTokens")
    }
}

/// The token of `host` that needs no program: the one saved in Settings, which is for
/// `default_domain`, or `{vars}_TOKEN` when `{vars}_HOST` names `domain`. Empty without one.
pub(crate) fn own_token(
    host: PrHost,
    domain: &str,
    default_domain: &str,
    vars: &str,
) -> Result<String> {
    let read = source_hosts().and_then(|hosts| hosts.tokens.read);
    if let Some(read) = read.filter(|_| domain == default_domain) {
        let saved = read(host).map_err(Error::InvalidInput)?;
        if !saved.is_empty() {
            return Ok(saved);
        }
    }
    let var = |name: &str| std::env::var(format!("{vars}_{name}")).unwrap_or_default();
    Ok(variable_token(domain, default_domain, var))
}

/// `TOKEN` of `var`, when its `HOST`, or `default_domain` without one, is `domain`.
fn variable_token(domain: &str, default_domain: &str, var: impl Fn(&str) -> String) -> String {
    let of = var("HOST");
    let of = match of.trim() {
        "" => default_domain,
        other => other,
    };
    match of.eq_ignore_ascii_case(domain) {
        true => var("TOKEN").trim().to_owned(),
        false => String::new(),
    }
}

/// Where `host`'s API is, when a test says.
pub(crate) fn api_base(host: PrHost) -> Option<String> {
    let apis = source_hosts()?.tokens.apis;
    apis.into_iter()
        .find_map(|(of, base)| (of == host).then_some(base))
}

/// Which saved Bitbucket token is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitbucketToken {
    /// A Cloud access token.
    Access,
    /// An Atlassian API token, which goes with the email.
    Api,
    /// The Data Center server's HTTP access token.
    Server,
}

/// Reads a saved token when a call needs it; empty when none is saved.
pub type ReadBitbucketToken =
    Arc<dyn Fn(BitbucketToken) -> std::result::Result<String, String> + Send + Sync>;

#[derive(Clone, Default)]
pub struct BitbucketAccounts {
    /// The Data Center server's address, which may have a path; empty without one.
    pub server: String,
    /// The Atlassian account the API token is of.
    pub email: String,
    pub read_token: Option<ReadBitbucketToken>,
    /// Another address for Cloud's API, which only tests set.
    pub cloud_api: String,
}

impl std::fmt::Debug for BitbucketAccounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BitbucketAccounts")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl BitbucketAccounts {
    pub(crate) fn token(&self, which: BitbucketToken) -> Result<String> {
        match &self.read_token {
            Some(read) => read(which).map_err(Error::InvalidInput),
            None => Ok(String::new()),
        }
    }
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
    let hosts = source_hosts()?;
    if crate::bitbucket_dc::serves(&hosts.bitbucket.server, domain) {
        return Some(PrHost::Bitbucket);
    }
    crate::forgejo::knows_server(domain).then_some(PrHost::Forgejo)
}

/// The hosts that can be read today, in the order Settings shows them.
pub const SOURCE_HOSTS: [PrHost; 8] = [
    PrHost::GitHub,
    PrHost::GitLab,
    PrHost::Forgejo,
    PrHost::Bitbucket,
    PrHost::AzureDevOps,
    PrHost::GitCafe,
    PrHost::TanStackSource,
    PrHost::CursorOrigin,
];

/// Whether the program a host is read through is there, and who it is signed in as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostSignIn {
    Missing,
    SignedOut,
    SignedIn(Vec<String>),
    /// The program could not say.
    Unknown(String),
}

/// Reads the Forgejo and Gitea sign-ins that addresses are told apart by. It runs `gt`, so run
/// it off the UI thread.
pub fn refresh_sign_ins() {
    crate::forgejo::refresh_logins();
}

/// Asks `host`'s program who is signed in, so run it off the UI thread.
pub fn host_sign_in(host: PrHost) -> HostSignIn {
    // A host switched off has no program run and no request sent for it. `gh` and `glab` are
    // refused where they are started.
    if is_off(host) && !matches!(host, PrHost::GitHub | PrHost::GitLab) {
        return HostSignIn::SignedOut;
    }
    let accounts = |accounts: Vec<String>| {
        if accounts.is_empty() {
            HostSignIn::SignedOut
        } else {
            HostSignIn::SignedIn(accounts)
        }
    };
    let dir = std::env::temp_dir();
    match host {
        PrHost::GitHub => match crate::gh_logins() {
            Ok(Some(logins)) => accounts(
                logins
                    .into_iter()
                    .filter(|login| login.ok)
                    .map(|login| format!("{} on {}", login.login, login.host))
                    .collect(),
            ),
            Ok(None) => HostSignIn::Missing,
            // The words are for the row, without the kind of error before them.
            Err(crate::Error::InvalidInput(why)) => HostSignIn::Unknown(why),
            Err(error) => HostSignIn::Unknown(error.to_string()),
        },
        // It fails as a whole when one host's sign-in does, so the words are read, not the exit.
        PrHost::GitLab => match run_cli(&dir, "glab", &["auth".into(), "status".into()]) {
            Ok(Some(out)) => accounts(glab_accounts(&format!("{}\n{}", out.stdout, out.stderr))),
            Ok(None) => HostSignIn::Missing,
            Err(error) => HostSignIn::Unknown(error.to_string()),
        },
        PrHost::Forgejo => crate::forgejo::sign_in(),
        PrHost::Bitbucket => bitbucket_sign_in(),
        PrHost::AzureDevOps => crate::azure::sign_in(),
        PrHost::GitCafe => own_sign_in(
            crate::gitcafe::has_token(),
            crate::gitcafe::DOMAINS[0],
            crate::gitcafe::viewer_name,
        ),
        PrHost::TanStackSource => own_sign_in(
            crate::tanstack::has_token(),
            crate::tanstack::DOMAIN,
            crate::tanstack::viewer_name,
        ),
        PrHost::CursorOrigin => crate::cursor_origin::sign_in(),
        _ => HostSignIn::Missing,
    }
}

/// Asks Cloud and the saved server who the saved tokens belong to.
fn bitbucket_sign_in() -> HostSignIn {
    let Some(saved) = source_hosts().map(|hosts| hosts.bitbucket) else {
        return HostSignIn::SignedOut;
    };
    let has = |which| saved.token(which).is_ok_and(|token| !token.is_empty());
    let mut accounts = Vec::new();
    let mut failed = None;
    let mut add = |found: Result<String>, on: &str| match found {
        Ok(name) if name.is_empty() => accounts.push(on.to_owned()),
        Ok(name) => accounts.push(format!("{name} on {on}")),
        Err(error) => failed = Some(error.to_string()),
    };
    if has(BitbucketToken::Access) || (!saved.email.is_empty() && has(BitbucketToken::Api)) {
        add(crate::bitbucket::cloud_viewer(), "bitbucket.org");
    }
    if !saved.server.is_empty() && has(BitbucketToken::Server) {
        add(crate::bitbucket_dc::viewer_of(&saved.server), &saved.server);
    }
    match failed {
        Some(why) => HostSignIn::Unknown(why),
        None if accounts.is_empty() => HostSignIn::SignedOut,
        None => HostSignIn::SignedIn(accounts),
    }
}

/// The sign-in of a host with one server: whether there is a token, then whose it is.
fn own_sign_in(
    has_token: Result<bool>,
    domain: &str,
    viewer: fn(&str) -> Result<String>,
) -> HostSignIn {
    let signed_in = |name: String| HostSignIn::SignedIn(vec![format!("{name} on {domain}")]);
    match has_token.and_then(|has| has.then(|| viewer(domain)).transpose()) {
        Ok(None) => HostSignIn::SignedOut,
        Ok(Some(name)) => signed_in(name),
        Err(error) => HostSignIn::Unknown(error.to_string()),
    }
}

/// The accounts in what `glab auth status` prints; nothing else of it is kept.
fn glab_accounts(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let (_, said) = line.split_once("Logged in to ")?;
            let mut words = said.split_whitespace();
            let host = words.next()?;
            // "as USER" or "account USER".
            let user = words.nth(1)?;
            Some(format!("{user} on {host}"))
        })
        .collect()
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
    /// Fills `result` with what the host took, and tells `posted` as it does.
    fn review(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        review: &ReviewSubmission,
        result: &mut ReviewResult,
        posted: &mut dyn FnMut(Posted),
    ) -> Result<()>;
    /// Where a fork's head is fetched from: the fork's path when it is not the repository
    /// itself, and the ref.
    fn fork_head(&self, _repo: &RepoId, number: u64) -> Result<(Option<String>, String)> {
        Ok((None, format!("refs/pull/{number}/head")))
    }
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
    /// Creates `name`, written as [`PublishHost::path_hint`](crate::PublishHost::path_hint)
    /// shows. Sent once.
    fn create_repository(&self, _dir: &Path, _name: &str, _private: bool) -> Result<NewRepository> {
        Err(unsupported("This host cannot create repositories."))
    }
    /// The log of the check at `link`; `None` when the host holds none for it.
    fn check_log(&self, _dir: &Path, _repo: &RepoId, _link: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

/// The driver of `host`; `None` for GitHub, GitLab and hosts Perihelion does not read.
pub(crate) fn forge(host: PrHost) -> Option<&'static dyn Forge> {
    match host {
        PrHost::Forgejo => Some(&crate::forgejo::Forgejo),
        PrHost::Bitbucket => Some(&crate::bitbucket::Cloud),
        PrHost::AzureDevOps => Some(&crate::azure::Azure),
        PrHost::GitCafe => Some(&crate::gitcafe::GitCafe),
        PrHost::TanStackSource => Some(&crate::tanstack::TanStack),
        PrHost::CursorOrigin => Some(&crate::cursor_origin::CursorOrigin),
        _ => None,
    }
}

/// [`forge`] for the server `repo` is on: Bitbucket has two editions.
pub(crate) fn forge_for(repo: &RepoId) -> Option<&'static dyn Forge> {
    match repo.host {
        PrHost::Bitbucket if repo.domain != "bitbucket.org" => {
            Some(&crate::bitbucket_dc::DataCenter)
        }
        host => forge(host),
    }
}

pub(crate) fn unsupported(why: &str) -> Error {
    Error::InvalidInput(why.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variables_token_is_for_the_server_the_variables_name() {
        let with = |host: &'static str| {
            move |name: &str| match name {
                "HOST" => host.to_owned(),
                _ => " secret ".to_owned(),
            }
        };
        let token = |domain, host| variable_token(domain, "git.cafe", with(host));
        assert_eq!(token("git.cafe", ""), "secret");
        assert_eq!(token("staging.git.cafe", ""), "");
        assert_eq!(token("staging.git.cafe", "staging.git.cafe"), "secret");
        assert_eq!(token("git.cafe", "staging.git.cafe"), "");
    }

    #[test]
    fn glab_status_names_the_accounts_and_never_the_token() {
        let said = "gitlab.com\n  \u{2713} Logged in to gitlab.com as ana (/h/config.yml)\n  \
                    \u{2713} Token: glpat-secret\ncode.example\n  x gitlab: 401\n  \
                    \u{2713} Logged in to code.example account bo (keyring)\n";
        assert_eq!(
            glab_accounts(said),
            ["ana on gitlab.com", "bo on code.example"]
        );
    }
}

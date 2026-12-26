//! Starting a repository and putting one on a source host for the first time.

use std::path::Path;

use crate::forge::{Forge as _, forge, unsupported};
use crate::git::{Git, LONG_TIMEOUT, NETWORK_TIMEOUT, head_sha};
use crate::pr::{CliOutput, PrHost, cli_failed, run_cli_on_chosen_host, write_failed};
use crate::{Error, Result};

/// `git init` in `dir`, on the user's `init.defaultBranch`, else `main`.
pub fn init_repository(dir: &Path) -> Result<()> {
    let configured = Git::new(dir, ["config", "--get", "init.defaultBranch"])
        .allow_exit(1)
        .run()?
        .text();
    let branch = if configured.is_empty() {
        "main"
    } else {
        &configured
    };
    Git::new(dir, ["init", "--quiet"])
        .arg(format!("--initial-branch={branch}"))
        .run()?;
    Ok(())
}

/// Makes the new folder `dir` a repository with a README and a first commit.
///
/// Returns why the commit failed (no identity, a signing key that is locked)
/// instead of failing: the project is still usable without it.
pub fn scaffold_repository(dir: &Path, readme: &str) -> Result<Option<String>> {
    init_repository(dir)?;
    std::fs::write(dir.join("README.md"), readme)?;
    // Named and forced, so a global ignore rule can't drop it.
    Git::new(dir, ["add", "--force", "--", "README.md"])
        .config("core.safecrlf=false")
        .run()?;
    let commit = Git::new(dir, ["commit", "--quiet", "-m", "Initial commit"])
        .timeout(LONG_TIMEOUT)
        .run();
    Ok(commit.err().map(|error| commit_failure(&error.to_string())))
}

fn commit_failure(said: &str) -> String {
    let identity = [
        "identity unknown",
        "tell me who you are",
        "no email was given",
    ];
    let lower = said.to_lowercase();
    if identity.iter().any(|sign| lower.contains(sign)) {
        return "Git has no name or email on this machine. Set user.name and user.email, then commit."
            .to_owned();
    }
    said.lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or("Git could not make the first commit.")
        .trim()
        .to_owned()
}

/// A part of a repository's path: what a host takes as a name, and nothing that reads as a
/// flag, a path or a file.
fn valid_part(part: &str, spaces: bool) -> bool {
    !part.is_empty()
        && !part.starts_with(['-', '.'])
        && part.trim() == part
        && part.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') || (spaces && c == ' ')
        })
}

/// Where a repository is put, T3 Code's publish providers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishHost {
    GitHub,
    GitLab,
    Forgejo,
    Bitbucket,
    BitbucketDataCenter,
    AzureDevOps,
    GitCafe,
    TanStackSource,
    CursorOrigin,
}

impl PublishHost {
    /// In T3 Code's order.
    pub const ALL: [Self; 9] = [
        Self::GitHub,
        Self::GitLab,
        Self::Forgejo,
        Self::Bitbucket,
        Self::BitbucketDataCenter,
        Self::AzureDevOps,
        Self::GitCafe,
        Self::TanStackSource,
        Self::CursorOrigin,
    ];

    /// The host Settings switch off and sign in to.
    #[must_use]
    pub fn host(self) -> PrHost {
        match self {
            Self::GitHub => PrHost::GitHub,
            Self::GitLab => PrHost::GitLab,
            Self::Forgejo => PrHost::Forgejo,
            Self::Bitbucket | Self::BitbucketDataCenter => PrHost::Bitbucket,
            Self::AzureDevOps => PrHost::AzureDevOps,
            Self::GitCafe => PrHost::GitCafe,
            Self::TanStackSource => PrHost::TanStackSource,
            Self::CursorOrigin => PrHost::CursorOrigin,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Forgejo => "Forgejo / Gitea",
            Self::BitbucketDataCenter => "Bitbucket Data Center",
            _ => self.host().name(),
        }
    }

    /// The shape of the repository field.
    #[must_use]
    pub fn path_hint(self) -> &'static str {
        match self {
            Self::GitHub
            | Self::Forgejo
            | Self::GitCafe
            | Self::TanStackSource
            | Self::CursorOrigin => "owner/repo",
            Self::GitLab => "group/project",
            Self::Bitbucket => "workspace/repository",
            Self::BitbucketDataCenter => "PROJECT/repository",
            Self::AzureDevOps => "project/repository",
        }
    }

    /// Azure DevOps has no visibility of its own: the project's permissions decide.
    #[must_use]
    pub fn has_visibility(self) -> bool {
        !matches!(self, Self::AzureDevOps | Self::CursorOrigin)
    }

    /// TanStack Source and Cursor Origin serve git over HTTPS only.
    #[must_use]
    pub fn has_ssh(self) -> bool {
        !matches!(self, Self::TanStackSource | Self::CursorOrigin)
    }

    /// Refuses a path this host can't take, before anything is asked.
    fn check(self, name: &str) -> Result<()> {
        // A full address names the server too; the driver reads it.
        if matches!(self, Self::Forgejo | Self::AzureDevOps) && name.contains("://") {
            return Ok(());
        }
        let parts: Vec<&str> = name.split('/').collect();
        let spaces = self == Self::AzureDevOps;
        let count = match self {
            // GitHub also takes a plain name, the account's own.
            Self::GitHub => parts.len() <= 2,
            // Groups can be nested.
            Self::GitLab => parts.len() >= 2,
            _ => parts.len() == 2,
        };
        let part = |(at, part): (usize, &&str)| {
            // A person's own project on Data Center is `~name`.
            let part = match self == Self::BitbucketDataCenter && at == 0 {
                true => part.strip_prefix('~').unwrap_or(part),
                false => part,
            };
            valid_part(part, spaces)
        };
        if count && parts.iter().enumerate().all(part) {
            Ok(())
        } else {
            Err(Error::InvalidInput(format!(
                "Use letters, numbers, dots, dashes and underscores, as {}.",
                match self {
                    Self::GitHub => "name or owner/name",
                    _ => self.path_hint(),
                }
            )))
        }
    }
}

/// How the new remote is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishProtocol {
    Ssh,
    Https,
}

/// What to create and where.
#[derive(Clone, Copy, Debug)]
pub struct Publication<'a> {
    pub to: PublishHost,
    pub repository: &'a str,
    pub private: bool,
    /// `None` leaves GitHub's remote as `gh` set it up.
    pub protocol: Option<PublishProtocol>,
    pub remote: &'a str,
}

/// What became of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The repository's page; empty when the host did not say.
    pub web_url: String,
    /// The branch that was pushed; `None` when there is no commit yet, so only the remote
    /// was added.
    pub branch: Option<String>,
}

/// A repository a host has just made. Every word of it is from outside.
#[derive(Debug, Default)]
pub(crate) struct NewRepository {
    pub web_url: String,
    pub https_url: String,
    pub ssh_url: String,
}

/// `url` as a remote may hold it: a web or `ssh` address without a login or a token, never a
/// flag, a path on this machine or a transport that runs a command.
fn remote_address(url: &str) -> Result<String> {
    let scheme = ["https://", "http://", "ssh://"]
        .iter()
        .any(|scheme| url.starts_with(scheme));
    // `user@host:path`.
    let scp = !url.contains("://")
        && url
            .split_once(':')
            .is_some_and(|(host, _)| host.contains('@') && !host.contains('/'));
    if !(scheme || scp) || url.contains(char::is_whitespace) {
        return Err(Error::InvalidInput(
            "The host answered without a usable remote address.".into(),
        ));
    }
    crate::clone::parse_clone_url(&crate::clone::without_credentials(url))
}

/// The message of a push that failed once the repository was there, T3 Code's words.
fn push_failed(name: &str, remote: &str, new: &NewRepository, ssh: bool, said: &str) -> Error {
    let created =
        format!("Created {name} and added it as remote \"{remote}\", but the push failed");
    let lower = said.to_ascii_lowercase();
    let https = format!("git remote set-url {remote} {}", new.https_url);
    let why = if lower.contains("host key verification failed") {
        format!(
            " because the host's SSH key is not trusted yet. Verify it by connecting once with \
             ssh, or switch the remote to HTTPS with \"{https}\", then push again."
        )
    } else if ssh && lower.contains("permission denied (publickey") {
        format!(
            " because SSH authentication was rejected. Add an SSH key to your account, or \
             switch the remote to HTTPS with \"{https}\", then push again."
        )
    } else if lower.contains("authentication failed") || lower.contains("could not read username") {
        " because Git could not authenticate. Check your Git credentials, then push again."
            .to_owned()
    } else {
        format!(
            ". Fix the problem, then push again. {}",
            crate::clone::redact(said)
        )
    };
    Error::InvalidInput(format!("{created}{why}"))
}

/// Says to look before a create is tried again, when its answer was lost.
fn look_first(error: Error, host: PublishHost) -> Error {
    match error {
        Error::Unsure(why) => Error::Unsure(format!(
            "{why}\nThe repository may have been created: look on {} before you publish again.",
            host.label()
        )),
        error => error,
    }
}

/// Creates the GitHub repository `name` from the repository at `dir` with the `gh` program,
/// adds it as `origin` and pushes the current branch.
///
/// # Errors
/// As [`publish`].
pub fn publish_repository(dir: &Path, name: &str, private: bool, gh: &str) -> Result<()> {
    let publication = Publication {
        to: PublishHost::GitHub,
        repository: name,
        private,
        protocol: None,
        remote: "origin",
    };
    publish(dir, &publication, gh).map(drop)
}

/// Creates a repository on a host from the one at `dir`, adds it as a remote and pushes the
/// current branch. A remote that is already there is never replaced, a create is sent once,
/// and the push is never forced. `gh` is the GitHub CLI.
///
/// # Errors
/// [`Error::InvalidInput`] for a bad name, a remote that already exists, no branch checked
/// out, and when the host or the push fails; [`Error::Unsure`] when the create's answer was
/// lost.
pub fn publish(dir: &Path, publication: &Publication<'_>, gh: &str) -> Result<Published> {
    let Publication {
        to,
        repository: name,
        private,
        protocol,
        remote,
    } = *publication;
    to.check(name)?;
    if !valid_part(remote, false) {
        return Err(Error::InvalidInput("That is not a remote's name.".into()));
    }
    if crate::forge::is_off(to.host()) {
        return Err(Error::InvalidInput(format!(
            "{} is switched off in Settings \u{2192} Source control.",
            to.host().name()
        )));
    }
    let url_of = |remote: &str| Git::new(dir, ["remote", "get-url", remote]).run();
    if url_of(remote).is_ok() {
        return Err(Error::InvalidInput(format!(
            "This repository already has an {remote} remote."
        )));
    }
    // The full ref: a tag of the branch's name makes the short form `heads/name`.
    let head = Git::new(dir, ["symbolic-ref", "--quiet", "HEAD"])
        .allow_exit(1)
        .run()?;
    if head.code != 0 {
        return Err(Error::InvalidInput(
            "Check out a branch before publishing.".into(),
        ));
    }
    let head_ref = head.text();
    let commits = head_sha(dir)?.is_some();

    let mut new = match to {
        PublishHost::GitHub => create_on_github(dir, name, private, remote, gh),
        PublishHost::GitLab => create_on_gitlab(name, private),
        PublishHost::BitbucketDataCenter => {
            crate::bitbucket_dc::DataCenter.create_repository(dir, name, private)
        }
        _ => match forge(to.host()) {
            Some(forge) => forge.create_repository(dir, name, private),
            None => Err(unsupported("This host cannot create repositories.")),
        },
    }
    .map_err(|error| look_first(error, to))?;

    let ssh = protocol == Some(PublishProtocol::Ssh);
    if to == PublishHost::GitHub {
        // `gh` added the remote with the protocol of its own settings.
        let added = url_of(remote)?.text();
        let is_ssh = !added.starts_with("http");
        if protocol.is_some()
            && ssh != is_ssh
            && let Some(other) = crate::clone::other_protocol(&added)
        {
            Git::new(dir, ["remote", "set-url", remote])
                .arg(&other)
                .run()?;
        }
        new.https_url = match added.starts_with("http") {
            true => added,
            false => crate::clone::other_protocol(&added).unwrap_or(added),
        };
    } else {
        let wanted = match ssh && !new.ssh_url.is_empty() {
            true => &new.ssh_url,
            false => &new.https_url,
        };
        let url = remote_address(wanted)
            .map_err(|error| Error::InvalidInput(format!("Created {name}, but {error}")))?;
        Git::new(dir, ["remote", "add", remote])
            .arg(&url)
            .run()
            .map_err(|error| {
                Error::InvalidInput(format!(
                    "Created {name}, but the remote could not be added. {}",
                    crate::clone::redact(&error.to_string())
                ))
            })?;
    }
    let web_url = match new.web_url.starts_with("https://") || new.web_url.starts_with("http://") {
        true => crate::clone::without_credentials(&new.web_url),
        false => String::new(),
    };
    if !commits {
        return Ok(Published {
            web_url,
            branch: None,
        });
    }
    // Not `push_branch`: a branch that already tracks another remote would go there and
    // leave the new repository empty.
    Git::new(dir, ["push", "--porcelain", "-u", remote])
        .arg(format!("{head_ref}:{head_ref}"))
        .timeout(NETWORK_TIMEOUT)
        .run()
        .map_err(|error| push_failed(name, remote, &new, ssh, &error.to_string()))?;
    let branch = head_ref.strip_prefix("refs/heads/").unwrap_or(&head_ref);
    Ok(Published {
        web_url,
        branch: Some(branch.to_owned()),
    })
}

/// `gh repo create`, which also adds the remote.
fn create_on_github(
    dir: &Path,
    name: &str,
    private: bool,
    remote: &str,
    gh: &str,
) -> Result<NewRepository> {
    let visibility = if private { "--private" } else { "--public" };
    let args = [
        "repo",
        "create",
        name,
        visibility,
        "--source=.",
        &format!("--remote={remote}"),
    ]
    .map(str::to_owned);
    let out = match run_cli_on_chosen_host(dir, gh, &args, NETWORK_TIMEOUT) {
        Ok(out) => out,
        Err(error @ Error::Io(_)) => return Err(Error::Unsure(error.to_string())),
        Err(error) => return Err(error),
    };
    let Some(out) = out else {
        return Err(Error::InvalidInput(
            "The GitHub CLI (gh) isn't installed. Install it and run gh auth login.".into(),
        ));
    };
    if out.code != Some(0) {
        return Err(write_failed("gh", "repo create", &out));
    }
    let web_url = out
        .stdout
        .split_whitespace()
        .rfind(|word| word.starts_with("https://"))
        .unwrap_or_default()
        .to_owned();
    Ok(NewRepository {
        web_url,
        ..NewRepository::default()
    })
}

/// T3 Code's two calls: the group's id, then the project. On `glab`'s default server.
fn create_on_gitlab(name: &str, private: bool) -> Result<NewRepository> {
    // Outside any checkout: `glab` would take the server of a remote there.
    let dir = std::env::temp_dir();
    let run = |args: &[String]| match run_cli_on_chosen_host(&dir, "glab", args, NETWORK_TIMEOUT) {
        Ok(Some(out)) => Ok(out),
        Ok(None) => Err(Error::InvalidInput(
            "The GitLab CLI (glab) isn't installed. Install it and run glab auth login.".into(),
        )),
        Err(error) => Err(error),
    };
    let json = |out: &CliOutput| {
        serde_json::from_str::<serde_json::Value>(&out.stdout)
            .map_err(|_| Error::Parse("`glab` sent an answer that isn't JSON".into()))
    };
    let (group, project) = name
        .rsplit_once('/')
        .ok_or_else(|| Error::InvalidInput("Use group/project.".into()))?;
    let lookup = [
        "api".to_owned(),
        format!("namespaces/{}", crate::pr_actions::encode(group)),
    ];
    let out = run(&lookup)?;
    if out.code != Some(0) {
        return Err(cli_failed("glab", "api namespaces", &out));
    }
    let id = json(&out)?["id"]
        .as_u64()
        .ok_or_else(|| Error::InvalidInput(format!("GitLab has no group or user {group}.")))?;
    let visibility = if private { "private" } else { "public" };
    let mut args: Vec<String> = ["api", "--method", "POST", "projects"]
        .map(str::to_owned)
        .into();
    for field in [
        format!("path={project}"),
        format!("name={project}"),
        format!("visibility={visibility}"),
        format!("namespace_id={id}"),
    ] {
        args.extend(["--raw-field".to_owned(), field]);
    }
    let out = match run(&args) {
        Err(error @ Error::Io(_)) => return Err(Error::Unsure(error.to_string())),
        out => out?,
    };
    if out.code != Some(0) {
        return Err(write_failed("glab", "api projects", &out));
    }
    let made = json(&out).map_err(|error| Error::Unsure(error.to_string()))?;
    let text = |key: &str| made[key].as_str().unwrap_or_default().to_owned();
    let web_url = text("web_url");
    let https_url = match text("http_url_to_repo") {
        url if url.is_empty() => web_url.clone(),
        url => url,
    };
    Ok(NewRepository {
        web_url,
        https_url,
        ssh_url: text("ssh_url_to_repo"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_names() {
        let takes = |host: PublishHost, name: &str| host.check(name).is_ok();
        for name in ["harbor", "me/harbor-api", "a_b.c"] {
            assert!(takes(PublishHost::GitHub, name), "{name}");
        }
        for name in ["", "-x", "a/b/c", "a b", "../x", "x;rm", "/x"] {
            assert!(!takes(PublishHost::GitHub, name), "{name}");
        }
        assert!(takes(PublishHost::GitLab, "group/sub/project"));
        assert!(!takes(PublishHost::GitLab, "project"));
        assert!(takes(PublishHost::BitbucketDataCenter, "~ana/harbor"));
        assert!(!takes(PublishHost::Bitbucket, "~ana/harbor"));
        assert!(takes(PublishHost::AzureDevOps, "My Project/harbor"));
        assert!(takes(
            PublishHost::Forgejo,
            "http://code.example/forge/ana/harbor"
        ));
        for name in ["a/@b", "a/-b", "a/b c", "harbor"] {
            assert!(!takes(PublishHost::Forgejo, name), "{name}");
        }
    }

    #[test]
    fn only_a_remote_address_without_a_login_becomes_a_remote() {
        assert_eq!(
            remote_address("https://ana:sekret@code.example/a/b.git").unwrap(),
            "https://code.example/a/b.git"
        );
        assert_eq!(
            remote_address("git@code.example:a/b.git").unwrap(),
            "git@code.example:a/b.git"
        );
        for url in [
            "",
            "-oProxyCommand=x",
            "ext::sh -c x",
            "file:///tmp/x",
            "/tmp/x",
            "code.example/a/b",
            "ssh://-oProxyCommand=x/a",
        ] {
            assert!(remote_address(url).is_err(), "{url}");
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        Git::new(dir, args.iter().copied())
            .config("user.name=Perihelion")
            .config("user.email=perihelion@example.invalid")
            .config("commit.gpgsign=false")
            .run()
            .unwrap()
            .text()
    }

    /// A checkout with one commit below `home`, whose remote addresses `url` leads to a bare
    /// repository beside it, which is returned too.
    fn checkout(home: &Path, url: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let (work, bare) = (home.join("work"), home.join("bare.git"));
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(home, &["init", "-q", "--bare", "bare.git"]);
        let instead = format!("url.{}.insteadOf", bare.display());
        git(&work, &["config", &instead, url]);
        (work, bare)
    }

    fn to<'a>(host: PublishHost, repository: &'a str) -> Publication<'a> {
        Publication {
            to: host,
            repository,
            private: true,
            protocol: Some(PublishProtocol::Https),
            remote: "origin",
        }
    }

    /// The remote's address as it is saved, before `insteadOf`.
    fn saved(work: &Path, remote: &str) -> String {
        git(work, &["config", &format!("remote.{remote}.url")])
    }

    fn head_is_in(work: &Path, bare: &Path) {
        assert_eq!(
            git(bare, &["rev-parse", "refs/heads/main"]),
            git(work, &["rev-parse", "HEAD"])
        );
    }

    /// A `bitbucket.org` and a Data Center server, both at `at`.
    fn accounts(at: &str) {
        crate::set_source_hosts(Some(crate::SourceHosts {
            off: Vec::new(),
            bitbucket: crate::BitbucketAccounts {
                server: format!("http://{at}"),
                email: String::new(),
                read_token: Some(std::sync::Arc::new(|_| Ok("sekret".to_owned()))),
                cloud_api: format!("http://{at}/2.0"),
            },
            ..Default::default()
        }));
    }

    #[cfg(unix)]
    #[test]
    fn publishing_on_gitlab_asks_for_the_group_and_creates_once() {
        let glab = r#"echo "$*" >> "$HOME/calls"
case "$2" in
  namespaces/*) echo '{"id":7}';;
  *) echo '{"web_url":"https://gitlab.example/g/s/harbor","ssh_url_to_repo":"git@gitlab.example:g/s/harbor.git","http_url_to_repo":"https://gitlab.example/g/s/harbor.git"}';;
esac"#;
        let name = "publish::tests::publishing_on_gitlab_asks_for_the_group_and_creates_once";
        let Some(home) = crate::fake_server::in_child(name, &[("glab", glab)]) else {
            return;
        };
        let (work, bare) = checkout(&home, "https://gitlab.example/g/s/harbor.git");
        let published = publish(&work, &to(PublishHost::GitLab, "g/s/harbor"), "gh").unwrap();
        assert_eq!(published.branch.as_deref(), Some("main"));
        assert_eq!(published.web_url, "https://gitlab.example/g/s/harbor");
        head_is_in(&work, &bare);
        assert_eq!(
            saved(&work, "origin"),
            "https://gitlab.example/g/s/harbor.git"
        );
        let calls = std::fs::read_to_string(home.join("calls")).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                "api namespaces/g%2Fs",
                "api --method POST projects --raw-field path=harbor --raw-field name=harbor \
                 --raw-field visibility=private --raw-field namespace_id=7"
            ]
        );
        // The remote that is there now is kept, and nothing is asked.
        let again = publish(&work, &to(PublishHost::GitLab, "g/s/harbor"), "gh");
        assert!(
            again
                .unwrap_err()
                .to_string()
                .contains("already has an origin")
        );
        let calls_after = std::fs::read_to_string(home.join("calls")).unwrap();
        assert_eq!(calls_after, calls);
    }

    #[cfg(unix)]
    #[test]
    fn publishing_on_bitbucket_keeps_the_login_out_of_the_remote() {
        let name = "publish::tests::publishing_on_bitbucket_keeps_the_login_out_of_the_remote";
        let Some(home) = crate::fake_server::in_child(name, &[]) else {
            return;
        };
        let (at, got) = crate::fake_server::serve(|line| {
            let body = if line.starts_with("POST /2.0/repositories/ws/harbor") {
                r#"{"links":{"html":{"href":"https://bitbucket.org/ws/harbor"},"clone":[
                    {"name":"https","href":"https://ana@bitbucket.org/ws/harbor.git"},
                    {"name":"ssh","href":"git@bitbucket.org:ws/harbor.git"}]}}"#
            } else {
                r#"{"links":{"self":[{"href":"https://dc.example/projects/PRJ/repos/harbor"}],
                    "clone":[{"name":"http","href":"https://dc.example/scm/prj/harbor.git"},
                    {"name":"ssh","href":"ssh://git@dc.example:7999/prj/harbor.git"}]}}"#
            };
            (201, String::new(), body.to_owned())
        });
        accounts(&at);
        let (work, bare) = checkout(&home, "https://bitbucket.org/ws/harbor.git");
        publish(&work, &to(PublishHost::Bitbucket, "ws/harbor"), "gh").unwrap();
        assert_eq!(
            saved(&work, "origin"),
            "https://bitbucket.org/ws/harbor.git"
        );
        head_is_in(&work, &bare);
        // A second remote, over `ssh`, on the Data Center server, and public this time.
        let ssh = "ssh://git@dc.example:7999/prj/harbor.git";
        git(
            &work,
            &[
                "config",
                &format!("url.{}.pushInsteadOf", bare.display()),
                ssh,
            ],
        );
        let publication = Publication {
            private: false,
            protocol: Some(PublishProtocol::Ssh),
            remote: "work",
            ..to(PublishHost::BitbucketDataCenter, "prj/harbor")
        };
        publish(&work, &publication, "gh").unwrap();
        assert_eq!(saved(&work, "work"), ssh);
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().all(|call| call.auth == "Bearer sekret"));
        assert_eq!(got[0].body, r#"{"is_private":true,"scm":"git"}"#);
        assert_eq!(got[1].line, "POST /rest/api/latest/projects/PRJ/repos");
        assert_eq!(
            got[1].body,
            r#"{"name":"harbor","public":true,"scmId":"git"}"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_lost_answer_is_not_sent_again_and_says_to_look() {
        let name = "publish::tests::a_lost_answer_is_not_sent_again_and_says_to_look";
        let gh = "echo 'HTTP 502: Bad Gateway' >&2; exit 1";
        let Some(home) = crate::fake_server::in_child(name, &[("gh", gh)]) else {
            return;
        };
        let (at, got) = crate::fake_server::serve(|_| (0, String::new(), String::new()));
        accounts(&at);
        let (work, _) = checkout(&home, "https://bitbucket.org/ws/harbor.git");
        let error = publish(&work, &to(PublishHost::Bitbucket, "ws/harbor"), "gh").unwrap_err();
        assert!(error.unsure(), "{error}");
        assert!(error.to_string().contains("look on Bitbucket"), "{error}");
        assert_eq!(got.lock().unwrap().len(), 1);
        let gh = home.join("gh");
        let error = publish(
            &work,
            &to(PublishHost::GitHub, "harbor"),
            gh.to_str().unwrap(),
        )
        .unwrap_err();
        assert!(error.unsure(), "{error}");
        assert!(error.to_string().contains("look on GitHub"), "{error}");
        assert_eq!(git(&work, &["remote"]), "");
    }

    #[cfg(unix)]
    #[test]
    fn publishing_on_forgejo_uses_fjs_server_and_its_token_only() {
        let name = "publish::tests::publishing_on_forgejo_uses_fjs_server_and_its_token_only";
        let fj = "true";
        let Some(home) = crate::fake_server::in_child(name, &[("fj", fj)]) else {
            return;
        };
        let (at, got) = crate::fake_server::serve(|line| {
            let body = if line.starts_with("GET /api/v1/user") {
                r#"{"login":"ana"}"#
            } else {
                r#"{"html_url":"https://forge.example/team/harbor",
                    "clone_url":"https://forge.example/team/harbor.git",
                    "ssh_url":"git@forge.example:team/harbor.git"}"#
            };
            (200, String::new(), body.to_owned())
        });
        for data in [
            "Library/Application Support/forgejo-cli.forgejo-cli",
            ".local/share/forgejo-cli",
        ] {
            let dir = home.join(data);
            std::fs::create_dir_all(&dir).unwrap();
            let keys =
                format!(r#"{{"hosts":{{"{at}":{{"type":"Application","token":"sekret"}}}}}}"#);
            std::fs::write(dir.join("keys.json"), keys).unwrap();
        }
        crate::set_source_hosts(Some(crate::SourceHosts::default()));
        let (work, bare) = checkout(&home, "https://forge.example/team/harbor.git");
        // A remote over plain HTTP, so the fake server is reached that way.
        let up = format!("http://{at}/team/other.git");
        git(&work, &["remote", "add", "upstream", &up]);
        publish(&work, &to(PublishHost::Forgejo, "team/harbor"), "gh").unwrap();
        head_is_in(&work, &bare);
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[1].line, "POST /api/v1/orgs/team/repos");
        assert_eq!(got[1].auth, "token sekret");
        assert_eq!(
            got[1].body,
            r#"{"auto_init":false,"name":"harbor","private":true}"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn publishing_on_azure_names_the_project_and_adds_a_remote_without_a_commit() {
        let name = "publish::tests::publishing_on_azure_names_the_project_and_adds_a_remote_without_a_commit";
        let az = r#"echo "$*" >> "$HOME/calls"
echo '{"name":"harbor","webUrl":"https://dev.azure.com/o/My%20Project/_git/harbor","remoteUrl":"https://o@dev.azure.com/o/My%20Project/_git/harbor","sshUrl":"git@ssh.dev.azure.com:v3/o/My%20Project/harbor"}'"#;
        let Some(home) = crate::fake_server::in_child(name, &[("az", az)]) else {
            return;
        };
        let work = home.join("work");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        let publication = to(PublishHost::AzureDevOps, "My Project/harbor");
        let published = publish(&work, &publication, "gh").unwrap();
        assert_eq!(published.branch, None);
        assert_eq!(
            saved(&work, "origin"),
            "https://dev.azure.com/o/My%20Project/_git/harbor"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("calls")).unwrap().trim(),
            "repos create --detect true --name=harbor --project=My Project --only-show-errors \
             --output json"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_tag_named_like_the_branch_does_not_stop_the_push() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let (work, bare, gh) = (
            tmp.path().join("work"),
            tmp.path().join("bare.git"),
            tmp.path().join("gh"),
        );
        std::fs::create_dir(&work).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            Git::new(dir, args.iter().copied())
                .config("user.name=Perihelion")
                .config("user.email=perihelion@example.invalid")
                .config("commit.gpgsign=false")
                .config("tag.gpgsign=false")
                .run()
                .unwrap()
                .text()
        };
        git(&work, &["init", "-q", "-b", "v1"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&work, &["tag", "v1"]);
        git(tmp.path(), &["init", "-q", "--bare", "bare.git"]);
        // Stands in for `gh repo create`, which adds the remote.
        std::fs::write(
            &gh,
            format!("#!/bin/sh\ngit remote add origin '{}'\n", bare.display()),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        publish_repository(&work, "harbor", true, gh.to_str().unwrap()).unwrap();
        assert_eq!(
            git(&bare, &["rev-parse", "refs/heads/v1"]),
            git(&work, &["rev-parse", "HEAD"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn publishing_goes_to_the_host_the_user_chose() {
        use std::os::unix::fs::PermissionsExt as _;
        // `GH_HOST` is the whole process's, so the test starts itself again with it set.
        const DIR: &str = "PERIHELION_PUBLISH_HOST";
        if let Some(tmp) = std::env::var_os(DIR) {
            let tmp = std::path::PathBuf::from(tmp);
            let (work, gh) = (tmp.join("work"), tmp.join("gh"));
            std::fs::create_dir(&work).unwrap();
            init_repository(&work).unwrap();
            Git::new(&work, ["commit", "-q", "--allow-empty", "-m", "first"])
                .config("user.name=Perihelion")
                .config("user.email=perihelion@example.invalid")
                .config("commit.gpgsign=false")
                .run()
                .unwrap();
            Git::new(&tmp, ["init", "-q", "--bare", "bare.git"])
                .run()
                .unwrap();
            let script = format!(
                "#!/bin/sh\nprintf '%s' \"$GH_HOST\" > '{0}/host'\ngit remote add origin '{0}/bare.git'\n",
                tmp.display()
            );
            std::fs::write(&gh, script).unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
            publish_repository(&work, "harbor", true, gh.to_str().unwrap()).unwrap();
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "publish::tests::publishing_goes_to_the_host_the_user_chose",
            ])
            .env(DIR, tmp.path())
            .env("GH_HOST", "ghe.example.invalid")
            .status()
            .unwrap();
        assert!(status.success());
        let host = std::fs::read_to_string(tmp.path().join("host")).unwrap();
        assert_eq!(host, "ghe.example.invalid");
    }

    #[test]
    fn a_missing_identity_is_explained() {
        assert!(commit_failure("Author identity unknown\n...").contains("user.email"));
        assert_eq!(commit_failure("a\nfatal: no\n"), "fatal: no");
    }
}

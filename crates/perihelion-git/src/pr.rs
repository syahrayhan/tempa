//! GitHub pull request / GitLab merge request status and creation through the `gh` and `glab`
//! command line tools. Parsing is split into pure helpers so it can be tested offline.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::{NewPull, forge, forge_for};
use crate::git::{Git, absolute, run_keeping_tail, run_with_input};
use crate::pr_detail::RepoId;
use crate::{Error, Result};

/// The hosting service behind the `origin` remote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrHost {
    /// github.com or a GitHub Enterprise host.
    GitHub,
    /// gitlab.com or a self-hosted GitLab.
    GitLab,
    /// bitbucket.org or a self-hosted Bitbucket (detection only; no CLI support yet).
    Bitbucket,
    /// Forgejo, Gitea or Codeberg (detection only; no CLI support yet).
    Forgejo,
    /// dev.azure.com or Visual Studio Team Services (detection only; no CLI support yet).
    AzureDevOps,
    /// git.cafe and its staging server.
    GitCafe,
    /// source.tanstack.com.
    TanStackSource,
    /// origin.cursor.com.
    CursorOrigin,
    /// Anything else, or no `origin` remote.
    Other,
}

/// A pull request (GitHub) or merge request (GitLab).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestInfo {
    /// Which service it lives on.
    pub host: PrHost,
    /// PR number, or the merge request `iid`.
    pub number: u64,
    /// Title as shown on the host.
    pub title: String,
    /// Web URL.
    pub url: String,
    /// Upper-case state: `OPEN`, `MERGED` or `CLOSED` (GitLab's `opened` is mapped to `OPEN`).
    pub state: String,
    /// True for draft pull requests / draft merge requests.
    pub is_draft: bool,
    /// Source branch.
    pub head_branch: String,
    /// Target branch.
    pub base_branch: String,
    /// Full SHA of the head commit; empty when the host did not send it.
    #[serde(default)]
    pub head_sha: String,
    /// When it merged, or else closed (RFC 3339); empty while open or unknown.
    #[serde(default)]
    pub ended_at: String,
}

/// Classifies a remote URL (`https://`, `ssh://` or scp-like `git@host:path`) by its host name.
pub fn pr_host_from_url(url: &str) -> PrHost {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    // These two are one server each, and their tokens go to no other name.
    if crate::gitcafe::DOMAINS.contains(&host.as_str()) {
        PrHost::GitCafe
    } else if host == crate::tanstack::DOMAIN {
        PrHost::TanStackSource
    } else if host == crate::cursor_origin::DOMAIN {
        PrHost::CursorOrigin
    } else if host.contains("gitlab") {
        PrHost::GitLab
    } else if host.contains("github") {
        PrHost::GitHub
    } else if host.contains("bitbucket") {
        PrHost::Bitbucket
    } else if host.contains("forgejo") || host.contains("gitea") || host == "codeberg.org" {
        PrHost::Forgejo
    } else if host.contains("dev.azure.com") || host.ends_with("visualstudio.com") {
        PrHost::AzureDevOps
    } else {
        PrHost::Other
    }
}

/// Detects the host of the `origin` remote; [`PrHost::Other`] when there is none.
pub fn detect_pr_host(dir: &Path) -> PrHost {
    let Ok(dir) = absolute(dir) else {
        return PrHost::Other;
    };
    Git::new(&dir, ["remote", "get-url", "origin"])
        .run()
        .map_or(PrHost::Other, |o| {
            let remote = o.text();
            crate::items::learn_server(&remote);
            crate::items::remote_host(&remote)
        })
}

pub(crate) fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value> {
    v.get(key)
        .ok_or_else(|| Error::Parse(format!("missing field `{key}` in PR json")))
}

pub(crate) fn str_field(v: &Value, key: &str) -> Result<String> {
    field(v, key)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| Error::Parse(format!("field `{key}` is not a string")))
}

pub(crate) fn num_field(v: &Value, key: &str) -> Result<u64> {
    field(v, key)?
        .as_u64()
        .ok_or_else(|| Error::Parse(format!("field `{key}` is not a number")))
}

/// A string field, empty when it is missing or `null`.
pub(crate) fn opt_str(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn ended_at(v: &Value, merged: &str, closed: &str) -> String {
    let at = opt_str(v, merged);
    if at.is_empty() {
        opt_str(v, closed)
    } else {
        at
    }
}

pub(crate) fn parse_json(json: &str) -> Result<Value> {
    serde_json::from_str(json).map_err(|e| Error::Parse(format!("invalid PR json: {e}")))
}

/// Parses the output of `gh pr view --json number,title,url,state,isDraft,headRefName,baseRefName`.
pub fn parse_github_pr(json: &str) -> Result<PullRequestInfo> {
    github_pr_from_value(&parse_json(json)?)
}

pub(crate) fn github_pr_from_value(v: &Value) -> Result<PullRequestInfo> {
    Ok(PullRequestInfo {
        host: PrHost::GitHub,
        number: num_field(v, "number")?,
        title: str_field(v, "title")?,
        url: str_field(v, "url")?,
        state: str_field(v, "state")?.to_ascii_uppercase(),
        is_draft: v.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        head_branch: str_field(v, "headRefName")?,
        base_branch: str_field(v, "baseRefName")?,
        head_sha: opt_str(v, "headRefOid"),
        ended_at: ended_at(v, "mergedAt", "closedAt"),
    })
}

/// Parses the output of `glab mr view -F json`.
pub fn parse_gitlab_mr(json: &str) -> Result<PullRequestInfo> {
    gitlab_mr_from_value(&parse_json(json)?)
}

pub(crate) fn gitlab_mr_from_value(v: &Value) -> Result<PullRequestInfo> {
    let title = str_field(v, "title")?;
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let is_draft = flag("draft")
        || flag("work_in_progress")
        || title.starts_with("Draft:")
        || title.starts_with("[Draft]");
    let state = match str_field(v, "state")?.as_str() {
        "opened" => "OPEN".to_string(),
        other => other.to_ascii_uppercase(),
    };
    Ok(PullRequestInfo {
        host: PrHost::GitLab,
        number: num_field(v, "iid")?,
        title,
        url: str_field(v, "web_url")?,
        state,
        is_draft,
        head_branch: str_field(v, "source_branch")?,
        base_branch: str_field(v, "target_branch")?,
        head_sha: opt_str(v, "sha"),
        ended_at: ended_at(v, "merged_at", "closed_at"),
    })
}

pub(crate) fn json_array(json: &str) -> Result<Vec<Value>> {
    match parse_json(json)? {
        Value::Array(items) => Ok(items),
        _ => Err(Error::Parse("expected a json array".to_string())),
    }
}

/// Parses the output of `gh pr list --json number,title,url,state,isDraft,headRefName,baseRefName`.
pub fn parse_github_pr_list(json: &str) -> Result<Vec<PullRequestInfo>> {
    json_array(json)?.iter().map(github_pr_from_value).collect()
}

fn parse_gitlab_mr_list(json: &str) -> Result<Vec<PullRequestInfo>> {
    json_array(json)?.iter().map(gitlab_mr_from_value).collect()
}

/// One CI check on a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrCheck {
    /// Check or job name.
    pub name: String,
    /// Raw `gh` state, for example `SUCCESS`, `FAILURE`, `PENDING`, `SKIPPED`.
    pub state: String,
    /// Details URL, when the check has one.
    pub link: Option<String>,
}

/// Parses the output of `gh pr checks --json name,state,link`.
pub fn parse_github_pr_checks(json: &str) -> Result<Vec<PrCheck>> {
    json_array(json)?
        .iter()
        .map(|v| {
            Ok(PrCheck {
                name: str_field(v, "name")?,
                state: str_field(v, "state")?.to_ascii_uppercase(),
                link: v
                    .get("link")
                    .and_then(Value::as_str)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string),
            })
        })
        .collect()
}

/// Time limit for one `gh` / `glab` call.
pub(crate) const CLI_TIMEOUT: Duration = Duration::from_secs(30);

/// Most bytes one `gh` / `glab` call may print; of a longer log, the end is kept.
const CLI_OUTPUT_LIMIT: u64 = 32 * 1024 * 1024;

pub(crate) struct CliOutput {
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// Runs a host CLI in `dir` with `timeout`. `Ok(None)` means the program is not installed.
pub(crate) fn run_cli_with_timeout(
    dir: &Path,
    program: &str,
    args: &[String],
    timeout: Duration,
) -> Result<Option<CliOutput>> {
    run_cli_input(dir, program, args, None, timeout)
}

/// [`run_cli_with_timeout`] that writes `input` to the program's stdin, so that bodies never
/// show up in the argument list.
pub(crate) fn run_cli_input(
    dir: &Path,
    program: &str,
    args: &[String],
    input: Option<String>,
    timeout: Duration,
) -> Result<Option<CliOutput>> {
    let mut cmd = cli_command(dir, program, args)?;
    let input = input.map(String::into_bytes);
    cli_output(
        limited(
            program,
            run_with_input(&mut cmd, input, timeout, CLI_OUTPUT_LIMIT),
        )?,
        true,
    )
}

/// [`run_cli_with_timeout`] keeping stdout as printed, for diffs whose trailing spaces count.
pub(crate) fn run_cli_raw(dir: &Path, program: &str, args: &[String]) -> Result<Option<CliOutput>> {
    let mut cmd = cli_command(dir, program, args)?;
    cli_output(
        limited(
            program,
            run_with_input(&mut cmd, None, CLI_TIMEOUT, CLI_OUTPUT_LIMIT),
        )?,
        false,
    )
}

fn limited(
    program: &str,
    result: std::io::Result<std::process::Output>,
) -> Result<std::io::Result<std::process::Output>> {
    match result {
        Ok(o) if o.stdout.len() as u64 > CLI_OUTPUT_LIMIT => Err(Error::Parse(format!(
            "`{program}` printed more than {CLI_OUTPUT_LIMIT} bytes"
        ))),
        result => Ok(result),
    }
}

/// [`run_cli_with_timeout`] for logs: of more than [`CLI_OUTPUT_LIMIT`] bytes, the end is kept.
pub(crate) fn run_cli_tail(
    dir: &Path,
    program: &str,
    args: &[String],
    timeout: Duration,
) -> Result<Option<CliOutput>> {
    let mut cmd = cli_command(dir, program, args)?;
    cli_output(run_keeping_tail(&mut cmd, timeout, CLI_OUTPUT_LIMIT), true)
}

/// [`run_cli_with_timeout`] for a call that names no repository because none exists yet:
/// the user's `GH_HOST` is what says which server that is.
pub(crate) fn run_cli_on_chosen_host(
    dir: &Path,
    program: &str,
    args: &[String],
    timeout: Duration,
) -> Result<Option<CliOutput>> {
    let mut cmd = cli_command(dir, program, args)?;
    // Also `glab`'s own variable for its default server.
    let var = match program {
        "glab" => "GITLAB_HOST",
        _ => "GH_HOST",
    };
    if let Some(host) = std::env::var_os(var) {
        cmd.env(var, host);
    }
    cli_output(run_keeping_tail(&mut cmd, timeout, CLI_OUTPUT_LIMIT), true)
}

/// [`run_cli_on_chosen_host`] on `host`, when the caller has settled which server it is.
pub(crate) fn run_cli_on_host(
    dir: &Path,
    program: &str,
    args: &[String],
    timeout: Duration,
    host: Option<&str>,
) -> Result<Option<CliOutput>> {
    let Some(host) = host else {
        return run_cli_on_chosen_host(dir, program, args, timeout);
    };
    let mut cmd = cli_command(dir, program, args)?;
    let var = match program {
        "glab" => "GITLAB_HOST",
        _ => "GH_HOST",
    };
    cmd.env(var, host);
    cli_output(run_keeping_tail(&mut cmd, timeout, CLI_OUTPUT_LIMIT), true)
}

/// Variables that would send `gh` or `glab` to another repository or host than the one asked.
const REDIRECTS: [&str; 10] = [
    "GH_REPO",
    "GH_HOST",
    "GITLAB_HOST",
    "GITLAB_URI",
    "GL_HOST",
    "GITLAB_API_HOST",
    "GITLAB_REPO",
    "GITLAB_GROUP",
    "REMOTE_ALIAS",
    "GIT_REMOTE_URL_VAR",
];

/// Every `gh` and `glab` call is built here, so the account a `gh` call uses is decided in one
/// place.
fn cli_command(dir: &Path, program: &str, args: &[String]) -> Result<Command> {
    let host = match program {
        "gh" => Some(PrHost::GitHub),
        "glab" => Some(PrHost::GitLab),
        _ => None,
    };
    if let Some(host) = host.filter(|host| crate::forge::is_off(*host)) {
        return Err(Error::InvalidInput(format!(
            "{} is switched off in Settings \u{2192} Source control.",
            host.name()
        )));
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("NO_COLOR", "1")
        .env("GH_PROMPT_DISABLED", "1")
        .env("CAFE_NO_UPDATE_CHECK", "1")
        .env("SRC_NO_TELEMETRY", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("AZURE_CORE_NO_COLOR", "true")
        // `az` would otherwise install an extension, or ask to, in the middle of a call.
        .env("AZURE_EXTENSION_USE_DYNAMIC_INSTALL", "no")
        .env("GIT_TERMINAL_PROMPT", "0");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"]
        .into_iter()
        .chain(REDIRECTS)
    {
        cmd.env_remove(var);
    }
    if program == "src" {
        // It would answer in place of the login asked for; it is read on its own.
        cmd.env_remove("SRC_TOKEN");
    }
    if program == "gh" {
        cmd.envs(crate::gh_auth::gh_env(dir, args)?);
    }
    Ok(cmd)
}

fn cli_output(
    result: std::io::Result<std::process::Output>,
    trim: bool,
) -> Result<Option<CliOutput>> {
    match result {
        Ok(o) => Ok(Some(CliOutput {
            code: o.status.code(),
            stdout: {
                let text = String::from_utf8_lossy(&o.stdout);
                if trim { text.trim() } else { &text }.to_string()
            },
            stderr: String::from_utf8_lossy(&o.stderr).trim().to_string(),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Runs a host CLI in `dir`. `Ok(None)` means the program is not installed.
pub(crate) fn run_cli(dir: &Path, program: &str, args: &[String]) -> Result<Option<CliOutput>> {
    run_cli_with_timeout(dir, program, args, CLI_TIMEOUT)
}

pub(crate) fn cli_failed(program: &str, what: &str, out: &CliOutput) -> Error {
    let code = out
        .code
        .map_or_else(|| "signal".to_string(), |c| c.to_string());
    Error::InvalidInput(format!(
        "`{program} {what}` failed (exit {code}): {}",
        out.stderr
    ))
}

/// What a failed call says when nothing left this machine, or `gh` itself declined to send it.
const NOT_SENT: [&str; 16] = [
    "error connecting to",
    "no such host",
    "could not resolve host",
    "connection refused",
    "network is unreachable",
    "dial tcp",
    "x509:",
    "failed to verify certificate",
    "auth login",
    "not logged",
    "unknown flag",
    "unknown command",
    "is not mergeable",
    "can't be reopened",
    "already exists:",
    "must first push the current branch",
];

/// Whether a failed call that changes something is known to have changed nothing: the host
/// turned it down with a 4xx or in its own words, or nothing reached it. A 5xx, a dropped
/// connection or an answer that cannot be read proves neither.
fn refused(out: &CliOutput) -> bool {
    let said = out.stderr.to_ascii_lowercase();
    // `gh` says `HTTP 422`, `glab` `https://…: 405 {message: …}`.
    let status = |class: u8| {
        ["http ", ": "].iter().any(|before| {
            said.match_indices(before).any(|(at, _)| {
                let rest = &said.as_bytes()[at + before.len()..];
                matches!(rest, [c, a, b, ..] if *c == class && a.is_ascii_digit()
                    && b.is_ascii_digit() && !rest.get(3).is_some_and(u8::is_ascii_digit))
            })
        })
    };
    if status(b'5') {
        return false;
    }
    // A GraphQL call that ran and names what it would not do.
    let graphql = (said.contains("graphql:") || out.stdout.contains("\"errors\""))
        && !["something went wrong", "timeout", "timed out"]
            .iter()
            .any(|vague| said.contains(vague));
    // `gh` exits 4 when it is not signed in.
    status(b'4') || graphql || out.code == Some(4) || NOT_SENT.iter().any(|s| said.contains(s))
}

/// [`cli_failed`] for a call that changes something on the host.
pub(crate) fn write_failed(program: &str, what: &str, out: &CliOutput) -> Error {
    match cli_failed(program, what, out) {
        Error::InvalidInput(message) if !refused(out) => Error::Unsure(message),
        error => error,
    }
}

/// The pull request / merge request of the current branch.
///
/// `Ok(None)` when the host is not GitHub/GitLab, the matching CLI is not installed, or the
/// branch has no PR. Other CLI failures (not logged in, no network) are errors.
pub fn current_pr(dir: &Path) -> Result<Option<PullRequestInfo>> {
    let dir = absolute(dir)?;
    let host = detect_pr_host(&dir);
    if let Some(forge) = forge(host) {
        return match (crate::origin_repo(&dir), crate::git::head_branch(&dir)?) {
            (Some(repo), Some(branch)) => forge_for(&repo)
                .unwrap_or(forge)
                .branch_pr(&dir, &repo, &branch),
            _ => Ok(None),
        };
    }
    view_pr(&dir, host, &[])
}

/// The pull request of the branch checked out in `dir`, as [`current_pr`], but of `repo` and
/// of no other: a fork's `gh` would answer with the parent's.
///
/// # Errors
/// As [`current_pr`], on a detached `HEAD`, and when the host answers with a pull request of
/// another repository or branch.
pub fn branch_pr_in(dir: &Path, repo: &RepoId) -> Result<Option<PullRequestInfo>> {
    let dir = absolute(dir)?;
    let branch = checked_out(&dir)?;
    if let Some(forge) = forge_for(repo) {
        return forge.branch_pr(&dir, repo, &branch);
    }
    let target = if repo.host == PrHost::GitHub {
        repo.slug()
    } else {
        format!("https://{}", repo.slug())
    };
    let Some(pr) = view_pr(&dir, repo.host, &[&branch, "-R", &target])? else {
        return Ok(None);
    };
    let of_repo = RepoId::from_pr_url(&pr.url).is_some_and(|of| of.same(repo));
    // `gh` reads a name of digits as a pull request's number.
    if !of_repo || pr.head_branch != branch {
        return Err(Error::InvalidInput(format!(
            "{} is not the pull request of `{branch}` in {}; pass number",
            pr.url, repo.path
        )));
    }
    Ok(Some(pr))
}

fn checked_out(dir: &Path) -> Result<String> {
    crate::git::head_branch(dir)?.ok_or_else(|| Error::InvalidInput("HEAD is detached".to_string()))
}

/// Pushes the branch checked out in `dir` to the branch of the same name on `origin`, for a
/// pull request of `repo`. Returns its name. Never forced.
///
/// # Errors
/// [`Error::InvalidInput`] on a detached `HEAD`, a protected branch or one named in `refused`,
/// and when `origin` pushes elsewhere than `repo`; [`Error::Git`] when the push fails.
pub fn push_for_pull_request(dir: &Path, repo: &RepoId, refused: &[&str]) -> Result<String> {
    let dir = absolute(dir)?;
    let branch = checked_out(&dir)?;
    if crate::is_protected_branch(&branch) || refused.contains(&branch.as_str()) {
        return Err(Error::InvalidInput(format!(
            "`{branch}` is a protected, default or base branch; switch to another one first"
        )));
    }
    let pushes = Git::new(&dir, ["remote", "get-url", "--push", "--all", "origin"])
        .run()?
        .text();
    if pushes.is_empty()
        || !pushes
            .lines()
            .all(|url| crate::repo_of_remote(url).is_some_and(|to| to.same(repo)))
    {
        let alias = pushes.lines().find_map(crate::alias_refusal);
        return Err(Error::InvalidInput(alias.unwrap_or_else(|| {
            format!("`origin` pushes elsewhere than {}", repo.path)
        })));
    }
    let upstream = Git::new(&dir, ["config", "--get"])
        .arg(format!("branch.{branch}.merge"))
        .allow_exit(1)
        .run()?
        .text();
    let mut push = Git::new(&dir, ["push", "--porcelain"]);
    // What the branch already tracks is the user's choice.
    if upstream.is_empty() {
        push = push.arg("-u");
    }
    push.arg("origin")
        .arg(format!("refs/heads/{branch}:refs/heads/{branch}"))
        .timeout(crate::git::NETWORK_TIMEOUT)
        .run()?;
    Ok(branch)
}

/// The name of `repo`'s default branch, as the host has it.
///
/// # Errors
/// When the CLI is missing or the host does not say.
pub fn default_branch_of(dir: &Path, repo: &RepoId) -> Result<String> {
    let dir = absolute(dir)?;
    if let Some(forge) = forge_for(repo) {
        return forge.default_branch(&dir, repo);
    }
    let (program, path) = if repo.host == PrHost::GitHub {
        ("gh", format!("repos/{}", repo.path))
    } else {
        (
            "glab",
            format!("projects/{}", crate::pr_actions::encode(&repo.path)),
        )
    };
    let args = ["api", "--hostname", &repo.domain, &path].map(String::from);
    let out = run_cli(&dir, program, &args)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(cli_failed(program, "api", &out));
    }
    str_field(&parse_json(&out.stdout)?, "default_branch")
}

/// `gh pr view` / `glab mr view`; `target` names the branch and repository, if not the folder's.
fn view_pr(dir: &Path, host: PrHost, target: &[&str]) -> Result<Option<PullRequestInfo>> {
    let (program, args, no_pr): (&str, &[&str], &[&str]) = match host {
        PrHost::GitHub => (
            "gh",
            &[
                "pr",
                "view",
                "--json",
                "number,title,url,state,isDraft,headRefName,baseRefName,headRefOid,mergedAt,closedAt",
            ],
            &[
                "no pull requests found",
                "could not resolve to a pullrequest",
            ],
        ),
        PrHost::GitLab => (
            "glab",
            &["mr", "view", "-F", "json"],
            &["no open merge request", "no merge request", "404 not found"],
        ),
        _ => return Ok(None),
    };
    let args: Vec<String> = args.iter().chain(target).map(|a| a.to_string()).collect();
    let Some(out) = run_cli(dir, program, &args)? else {
        return Ok(None);
    };
    if out.code == Some(0) {
        return if program == "gh" {
            parse_github_pr(&out.stdout)
        } else {
            parse_gitlab_mr(&out.stdout)
        }
        .map(Some);
    }
    let err = out.stderr.to_ascii_lowercase();
    if no_pr.iter().any(|m| err.contains(m)) {
        return Ok(None);
    }
    Err(cli_failed(program, &args[..2].join(" "), &out))
}

/// Pull request `number` of `repo`, `None` when the host has no CLI here.
pub fn pr_of_number(dir: &Path, repo: &RepoId, number: u64) -> Result<Option<PullRequestInfo>> {
    let dir = absolute(dir)?;
    if let Some(forge) = forge_for(repo) {
        return forge.pr_info(&dir, repo, number).map(Some);
    }
    let slug = format!("{}/{}", repo.domain, repo.path);
    let target = match repo.host {
        PrHost::GitHub => slug,
        _ => format!("https://{slug}"),
    };
    view_pr(&dir, repo.host, &[&number.to_string(), "-R", &target])
}

/// CI checks of the current branch's pull request (GitHub only).
///
/// Empty when the host is not GitHub, `gh` is not installed, the branch has no PR, or the PR
/// has no checks. `gh` exits non-zero for failing or pending checks but still prints the JSON,
/// so any JSON array on stdout is used regardless of the exit code.
pub fn pr_checks(dir: &Path) -> Result<Vec<PrCheck>> {
    let dir = absolute(dir)?;
    if detect_pr_host(&dir) != PrHost::GitHub {
        return Ok(Vec::new());
    }
    let args: Vec<String> = ["pr", "checks", "--json", "name,state,link"]
        .iter()
        .map(|a| a.to_string())
        .collect();
    let Some(out) = run_cli(&dir, "gh", &args)? else {
        return Ok(Vec::new());
    };
    if out.stdout.starts_with('[') {
        return parse_github_pr_checks(&out.stdout);
    }
    let err = out.stderr.to_ascii_lowercase();
    if out.code == Some(0)
        || err.contains("no pull requests found")
        || err.contains("no checks reported")
    {
        return Ok(Vec::new());
    }
    Err(cli_failed("gh", "pr checks", &out))
}

/// Open pull requests / merge requests of the repository, at most `limit` (GitHub and GitLab).
///
/// Empty when the host is unsupported or the matching CLI is not installed. Other CLI
/// failures (not logged in, no network) are errors.
pub fn list_open_prs(dir: &Path, limit: usize) -> Result<Vec<PullRequestInfo>> {
    match crate::items::page_repo(dir)? {
        Some(repo) => search_prs(dir, &repo, "open", "", limit, false),
        None => Ok(Vec::new()),
    }
}

/// The program and arguments that list the pull requests of `repo`; `fields` is what `gh`
/// is asked for.
pub(crate) fn list_args(
    repo: &RepoId,
    state: &str,
    query: &str,
    limit: usize,
    recently_updated: bool,
    fields: &str,
) -> (&'static str, Vec<String>) {
    let limit = limit.to_string();
    let slug = format!("{}/{}", repo.domain, repo.path);
    let github = repo.host == PrHost::GitHub;
    let (program, mut args) = if github {
        (
            "gh",
            vec![
                "pr".into(),
                "list".into(),
                "-R".into(),
                slug,
                format!("--state={state}"),
                format!("--limit={limit}"),
                "--json".into(),
                fields.into(),
            ],
        )
    } else {
        let mut args: Vec<String> = ["mr", "list", "-F", "json", "-R"].map(String::from).into();
        args.push(format!("https://{slug}"));
        args.push(format!("--per-page={limit}"));
        match state {
            "closed" => args.push("--closed".into()),
            "merged" => args.push("--merged".into()),
            "all" => args.push("--all".into()),
            _ => {}
        }
        ("glab", args)
    };
    // GitHub sorts through its search words, GitLab through a flag.
    let search = match (github, recently_updated) {
        (true, true) => format!("{query} sort:updated-desc").trim().to_string(),
        _ => query.to_string(),
    };
    if !search.is_empty() {
        args.push(format!("--search={search}"));
    }
    if recently_updated && !github {
        args.push("--order=updated_at".into());
    }
    (program, args)
}

/// Pull requests of `repo` in `state` (`open`, `closed`, `merged` or `all`), narrowed to
/// what the host matches for `query`.
pub fn search_prs(
    dir: &Path,
    repo: &RepoId,
    state: &str,
    query: &str,
    limit: usize,
    recently_updated: bool,
) -> Result<Vec<PullRequestInfo>> {
    let dir = absolute(dir)?;
    if let Some(forge) = forge_for(repo) {
        let rows = forge.rows(&dir, repo, state, query, limit)?;
        return Ok(rows.into_iter().map(|row| row.info).collect());
    }
    let github = repo.host == PrHost::GitHub;
    let fields =
        "number,title,url,state,isDraft,headRefName,baseRefName,headRefOid,mergedAt,closedAt";
    let (program, args) = list_args(repo, state, query, limit, recently_updated, fields);
    let out = run_cli(&dir, program, &args)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(cli_failed(program, &args[..2].join(" "), &out));
    }
    if out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    if github {
        parse_github_pr_list(&out.stdout)
    } else {
        parse_gitlab_mr_list(&out.stdout)
    }
}

/// Last `http(s)://` token in `text`, which is where `gh` and `glab` print the new PR's URL.
fn extract_url(text: &str) -> Option<String> {
    text.lines()
        .rev()
        .flat_map(|l| l.split_whitespace().rev())
        .find(|t| t.starts_with("https://") || t.starts_with("http://"))
        .map(str::to_string)
}

/// Opens a pull request / merge request for the current branch and returns its URL.
///
/// The branch must already be pushed (see [`push_branch`](crate::push_branch)).
///
/// # Errors
/// [`Error::InvalidInput`] when the host is unsupported, the CLI is missing, or it fails.
pub fn create_pr(dir: &Path, title: &str, body: &str, draft: bool) -> Result<String> {
    create_pr_into(dir, None, title, body, draft)
}

/// [`create_pr`] against `base`, or the repository's default branch.
pub fn create_pr_into(
    dir: &Path,
    base: Option<&str>,
    title: &str,
    body: &str,
    draft: bool,
) -> Result<String> {
    let dir = absolute(dir)?;
    let host = detect_pr_host(&dir);
    if forge(host).is_some() {
        let repo = crate::origin_repo(&dir)
            .ok_or_else(|| Error::InvalidInput("`origin` names no repository".to_owned()))?;
        let head = checked_out(&dir)?;
        return create_pr_in(&dir, &repo, &head, base, title, body, draft);
    }
    create_with(&dir, host, base, title, body, draft, &[])
}

/// [`create_pr_into`] of the branch `head` in `repo` and in no other.
///
/// # Errors
/// As [`create_pr_into`], and [`Error::Unsure`] when the address it prints is not `repo`'s.
pub fn create_pr_in(
    dir: &Path,
    repo: &RepoId,
    head: &str,
    base: Option<&str>,
    title: &str,
    body: &str,
    draft: bool,
) -> Result<String> {
    if let Some(forge) = forge_for(repo) {
        let new = NewPull {
            from: repo,
            head,
            base,
            title,
            body,
            draft,
        };
        return create_on(forge, &absolute(dir)?, repo, &new);
    }
    let args = head_args(repo, repo, head);
    create_named(dir, repo, &args, base, title, body, draft)
}

/// Pushes the checked-out branch as [`push_branch`](crate::push_branch) does and opens a pull
/// request of it in `repo`, which may be the parent of the fork it was pushed to.
///
/// # Errors
/// As [`create_pr_in`]. A failed push created no pull request.
pub fn create_pr_from(
    dir: &Path,
    repo: &RepoId,
    title: &str,
    body: &str,
    draft: bool,
) -> Result<String> {
    let dir = absolute(dir)?;
    crate::push_branch(&dir).map_err(|error| match error {
        Error::InvalidInput(_) => error,
        other => Error::InvalidInput(other.to_string()),
    })?;
    let branch = checked_out(&dir)?;
    let config = |key: &str| -> Result<String> {
        Ok(Git::new(&dir, ["config", "--get"])
            .arg(format!("branch.{branch}.{key}"))
            .allow_exit(1)
            .run()?
            .text())
    };
    let remote = Some(config("remote")?)
        .filter(|remote| !remote.is_empty())
        .unwrap_or_else(|| "origin".to_owned());
    let pushed = config("merge")?;
    let pushed = pushed.strip_prefix("refs/heads/").unwrap_or(&branch);
    let url = Git::new(&dir, ["remote", "get-url", "--push", "--"])
        .arg(&remote)
        .run()?
        .text();
    let from = crate::repo_of_remote(&url).ok_or_else(|| {
        Error::InvalidInput(crate::alias_refusal(&url).unwrap_or_else(|| {
            format!("Perihelion could not tell which repository `{remote}` pushes to.")
        }))
    })?;
    if let Some(forge) = forge_for(repo) {
        let new = NewPull {
            from: &from,
            head: pushed,
            base: None,
            title,
            body,
            draft,
        };
        return create_on(forge, &dir, repo, &new);
    }
    let args = head_args(repo, &from, pushed);
    create_named(&dir, repo, &args, None, title, body, draft)
}

fn create_on(
    forge: &dyn crate::forge::Forge,
    dir: &Path,
    repo: &RepoId,
    new: &NewPull<'_>,
) -> Result<String> {
    if new.title.trim().is_empty() {
        return Err(Error::InvalidInput("empty PR title".to_string()));
    }
    let url = forge.create(dir, repo, new)?;
    of_repo(url, repo)
}

/// `url`, when it is the address of a pull request of `repo`.
fn of_repo(url: String, repo: &RepoId) -> Result<String> {
    if RepoId::from_pr_url(&url).is_none_or(|of| !of.same(repo)) {
        return Err(Error::Unsure(format!(
            "{url} is not a pull request of {}",
            repo.path
        )));
    }
    Ok(url)
}

/// What names the repository a pull request opens in and the branch of `from` it is made of.
fn head_args(repo: &RepoId, from: &RepoId, branch: &str) -> Vec<String> {
    let fork = !from.same(repo);
    let mut args = vec!["-R".to_owned()];
    if repo.host == PrHost::GitHub {
        let owner = from.path.split('/').next().unwrap_or_default();
        args.push(repo.slug());
        args.push(if fork {
            format!("--head={owner}:{branch}")
        } else {
            format!("--head={branch}")
        });
    } else {
        args.push(format!("https://{}", repo.slug()));
        args.push(format!("--source-branch={branch}"));
        if fork {
            args.push(format!("--head={}", from.path));
        }
    }
    args
}

fn create_named(
    dir: &Path,
    repo: &RepoId,
    target: &[String],
    base: Option<&str>,
    title: &str,
    body: &str,
    draft: bool,
) -> Result<String> {
    let dir = absolute(dir)?;
    let target: Vec<&str> = target.iter().map(String::as_str).collect();
    let url = create_with(&dir, repo.host, base, title, body, draft, &target)?;
    of_repo(url, repo)
}

fn create_with(
    dir: &Path,
    host: PrHost,
    base: Option<&str>,
    title: &str,
    body: &str,
    draft: bool,
    target: &[&str],
) -> Result<String> {
    if title.trim().is_empty() {
        return Err(Error::InvalidInput("empty PR title".to_string()));
    }
    let (program, mut args) = match host {
        PrHost::GitHub => (
            "gh",
            vec![
                "pr".to_string(),
                "create".to_string(),
                format!("--title={title}"),
                format!("--body={body}"),
            ],
        ),
        PrHost::GitLab => (
            "glab",
            vec![
                "mr".to_string(),
                "create".to_string(),
                format!("--title={title}"),
                format!("--description={body}"),
                "--yes".to_string(),
            ],
        ),
        _ => {
            return Err(Error::InvalidInput(
                "origin is not a GitHub or GitLab remote".to_string(),
            ));
        }
    };
    if draft {
        args.push("--draft".to_string());
    }
    if let Some(base) = base {
        let flag = if program == "gh" {
            "--base"
        } else {
            "--target-branch"
        };
        args.push(format!("{flag}={base}"));
    }
    args.extend(target.iter().map(|a| a.to_string()));
    let out = run_cli_with_timeout(dir, program, &args, crate::git::NETWORK_TIMEOUT)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(write_failed(program, &args[..2].join(" "), &out));
    }
    extract_url(&out.stdout)
        .or_else(|| extract_url(&out.stderr))
        .ok_or_else(|| Error::Unsure(format!("no PR url in `{program}` output: {}", out.stdout)))
}

/// Checks out the pull request / merge request `number` of `repo` in `dir` with `gh pr checkout` or
/// `glab mr checkout` and returns the CLI's output.
///
/// # Errors
/// [`Error::InvalidInput`] when the host is unsupported, the CLI is missing, or it fails
/// (for example with a dirty working tree).
pub fn checkout_pr(dir: &Path, repo: &RepoId, number: u64) -> Result<String> {
    if let Some(forge) = forge_for(repo) {
        return crate::pr_checkout::checkout_head(&absolute(dir)?, forge, repo, number);
    }
    let n = number.to_string();
    let slug = repo.slug();
    run_pr_action(
        dir,
        ["pr", "checkout", &n, "-R", &slug].map(String::from),
        ["mr", "checkout", &n, "-R", &format!("https://{slug}")].map(String::from),
    )
}

/// Adds a comment (GitHub) or note (GitLab) to pull request / merge request `number`.
///
/// # Errors
/// [`Error::InvalidInput`] for an empty body, an unsupported host, a missing CLI, or a CLI
/// failure.
pub fn pr_comment(dir: &Path, number: u64, body: &str) -> Result<String> {
    if body.trim().is_empty() {
        return Err(Error::InvalidInput("empty comment body".to_string()));
    }
    let dir = absolute(dir)?;
    let host = detect_pr_host(&dir);
    if let (Some(forge), Some(repo)) = (forge(host), crate::origin_repo(&dir)) {
        let comment = crate::PrAction::Comment(body.to_owned());
        forge_for(&repo)
            .unwrap_or(forge)
            .change(&dir, &repo, number, &comment)?;
        return Ok(String::new());
    }
    let call = crate::pr_actions::comment_command(host, number, body)?;
    let out = crate::pr_actions::run_call(&dir, &call)?;
    Ok([out.stdout, out.stderr].join("\n").trim().to_string())
}

/// The PR / MR number at the end of a web URL such as `https://github.com/o/r/pull/12` or
/// `https://gitlab.com/o/r/-/merge_requests/7`.
pub fn pr_number_from_url(url: &str) -> Option<u64> {
    let path = url.trim().split(['?', '#']).next()?.trim_end_matches('/');
    let (rest, last) = path.rsplit_once('/')?;
    [
        "/pull",
        "/pulls",
        "/pull-requests",
        "/pullrequest",
        "/merge_requests",
    ]
    .iter()
    .any(|word| rest.ends_with(word))
    .then(|| last.parse().ok())
    .flatten()
}

/// Runs `gh_args` or `glab_args` depending on the `origin` host and returns the CLI's output.
fn run_pr_action<const N: usize, const M: usize>(
    dir: &Path,
    gh_args: [String; N],
    glab_args: [String; M],
) -> Result<String> {
    let dir = absolute(dir)?;
    let (program, args): (&str, &[String]) = match detect_pr_host(&dir) {
        PrHost::GitHub => ("gh", &gh_args),
        PrHost::GitLab => ("glab", &glab_args),
        _ => {
            return Err(Error::InvalidInput(
                "origin is not a GitHub or GitLab remote".to_string(),
            ));
        }
    };
    let out = run_cli_with_timeout(&dir, program, args, crate::git::NETWORK_TIMEOUT)?
        .ok_or_else(|| Error::InvalidInput(format!("`{program}` CLI not found on PATH")))?;
    if out.code != Some(0) {
        return Err(cli_failed(program, &args[..2].join(" "), &out));
    }
    // `gh` and `glab` report progress on stderr.
    Ok([out.stdout, out.stderr]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fork_names_its_owner_as_the_head() {
        let repo = |url: &str| RepoId::from_pr_url(url).unwrap();
        let up = repo("https://github.com/up/r/pull/1");
        let mine = repo("https://github.com/me/r/pull/1");
        assert_eq!(
            head_args(&up, &up, "b"),
            ["-R", "github.com/up/r", "--head=b"]
        );
        assert_eq!(
            head_args(&up, &mine, "b"),
            ["-R", "github.com/up/r", "--head=me:b"]
        );
        let up = repo("https://gitlab.com/g/r/-/merge_requests/1");
        let mine = repo("https://gitlab.com/me/r/-/merge_requests/1");
        assert_eq!(
            head_args(&up, &mine, "b"),
            [
                "-R",
                "https://gitlab.com/g/r",
                "--source-branch=b",
                "--head=me/r"
            ]
        );
    }

    #[test]
    fn only_a_4xx_or_a_call_that_never_left_is_a_refusal() {
        let failed = |code, stdout: &str, stderr: &str| CliOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        for (stdout, stderr) in [
            ("", "gh: Validation Failed (HTTP 422)"),
            (
                "",
                "PUT https://gitlab.com/api/v4/x: 405 {message: Method Not Allowed}",
            ),
            (
                "",
                "GraphQL: Pull request is in clean status (enablePullRequestAutoMerge)",
            ),
            (
                r#"{"errors":[{"type":"FORBIDDEN"}]}"#,
                "gh: Resource not accessible",
            ),
            ("", "error connecting to api.github.com"),
            ("", "Post \"https://x\": dial tcp: lookup x: no such host"),
            // What `gh pr create` says before it sends anything.
            (
                "",
                "a pull request for branch \"feat/x\" into branch \"main\" already exists:\n\
                 https://github.com/o/r/pull/1",
            ),
            (
                "",
                "aborted: you must first push the current branch to a remote, or use the --head flag",
            ),
        ] {
            assert!(refused(&failed(1, stdout, stderr)), "{stderr}");
        }
        assert!(refused(&failed(
            4,
            "",
            "To get started, run: gh auth login"
        )));
        for stderr in [
            "gh: Server Error (HTTP 502)",
            "POST https://gitlab.com/api/v4/x: 500 {message: 500 Internal Server Error}",
            "Post \"https://api.github.com/graphql\": EOF",
            "read tcp 10.0.0.1:443: read: connection reset by peer",
            "GraphQL: Something went wrong while executing your query.",
            "invalid character '<' looking for beginning of value",
            "",
        ] {
            assert!(!refused(&failed(1, "", stderr)), "{stderr}");
        }
    }

    const GH: &str = r#"{"baseRefName":"main","headRefName":"feat/x","isDraft":true,"number":42,
        "state":"OPEN","title":"Add x","url":"https://github.com/o/r/pull/42"}"#;
    const GL: &str = r#"{"iid":7,"title":"Draft: Fix y","state":"opened","draft":true,
        "source_branch":"fix-y","target_branch":"main","web_url":"https://gitlab.com/o/r/-/merge_requests/7"}"#;

    #[test]
    fn github_json() {
        let pr = parse_github_pr(GH).unwrap();
        assert_eq!(pr.host, PrHost::GitHub);
        assert_eq!((pr.number, pr.state.as_str()), (42, "OPEN"));
        assert!(pr.is_draft);
        assert_eq!(
            (pr.head_branch.as_str(), pr.base_branch.as_str()),
            ("feat/x", "main")
        );
        assert_eq!(pr.url, "https://github.com/o/r/pull/42");
        assert!(parse_github_pr("{}").is_err());
        assert!(parse_github_pr("nope").is_err());
    }

    #[test]
    fn gitlab_json() {
        let mr = parse_gitlab_mr(GL).unwrap();
        assert_eq!(mr.host, PrHost::GitLab);
        assert_eq!((mr.number, mr.state.as_str()), (7, "OPEN"));
        assert!(mr.is_draft);
        assert_eq!(mr.head_branch, "fix-y");
        let merged = GL
            .replace("opened", "merged")
            .replace("Draft: ", "")
            .replace("true", "false");
        let mr = parse_gitlab_mr(&merged).unwrap();
        assert_eq!(mr.state, "MERGED");
        assert!(!mr.is_draft);
    }

    #[test]
    fn host_from_url() {
        for (url, want) in [
            ("https://github.com/o/r.git", PrHost::GitHub),
            ("git@github.com:o/r.git", PrHost::GitHub),
            ("ssh://git@ssh.github.com:443/o/r.git", PrHost::GitHub),
            ("https://user:pw@GitHub.com/o/r", PrHost::GitHub),
            ("https://gitlab.com/o/r.git", PrHost::GitLab),
            ("git@gitlab.example.org:grp/sub/r.git", PrHost::GitLab),
            ("https://bitbucket.org/o/r.git", PrHost::Bitbucket),
            ("git@bitbucket.org:o/r.git", PrHost::Bitbucket),
            ("https://codeberg.org/o/r.git", PrHost::Forgejo),
            ("https://gitea.example.com/o/r.git", PrHost::Forgejo),
            ("https://forgejo.example.com/o/r", PrHost::Forgejo),
            ("https://dev.azure.com/org/proj/_git/r", PrHost::AzureDevOps),
            ("git@ssh.dev.azure.com:v3/org/proj/r", PrHost::AzureDevOps),
            (
                "https://org.visualstudio.com/proj/_git/r",
                PrHost::AzureDevOps,
            ),
            ("/srv/git/github.com/r.git", PrHost::Other),
            ("", PrHost::Other),
        ] {
            assert_eq!(pr_host_from_url(url), want, "{url}");
        }
    }

    #[test]
    fn github_list_json() {
        let list = format!("[{GH},{}]", GH.replace("42", "43").replace("true", "false"));
        let prs = parse_github_pr_list(&list).unwrap();
        assert_eq!(prs.len(), 2);
        assert_eq!((prs[1].number, prs[1].is_draft), (43, false));
        assert!(parse_github_pr_list("[]").unwrap().is_empty());
        assert!(parse_github_pr_list(GH).is_err());
        assert!(parse_github_pr_list("[{}]").is_err());
    }

    #[test]
    fn gitlab_list_json() {
        let prs = parse_gitlab_mr_list(&format!("[{GL}]")).unwrap();
        assert_eq!((prs.len(), prs[0].number), (1, 7));
        assert!(parse_gitlab_mr_list("{}").is_err());
    }

    #[test]
    fn github_checks_json() {
        let checks = parse_github_pr_checks(
            r#"[{"name":"build","state":"success","link":"https://x/1"},
                {"name":"lint","state":"PENDING","link":""}]"#,
        )
        .unwrap();
        assert_eq!(
            checks,
            vec![
                PrCheck {
                    name: "build".into(),
                    state: "SUCCESS".into(),
                    link: Some("https://x/1".into())
                },
                PrCheck {
                    name: "lint".into(),
                    state: "PENDING".into(),
                    link: None
                },
            ]
        );
        assert!(parse_github_pr_checks("[]").unwrap().is_empty());
        assert!(parse_github_pr_checks(r#"[{"state":"x"}]"#).is_err());
        assert!(parse_github_pr_checks("nope").is_err());
    }

    #[test]
    fn numbers_from_urls() {
        assert_eq!(
            pr_number_from_url("https://github.com/o/r/pull/12"),
            Some(12)
        );
        assert_eq!(
            pr_number_from_url("https://gitlab.com/o/r/-/merge_requests/7/"),
            Some(7)
        );
        assert_eq!(pr_number_from_url("https://github.com/o/r/issues/3"), None);
        assert_eq!(pr_number_from_url("nope"), None);
    }

    #[test]
    fn url_extraction() {
        assert_eq!(
            extract_url("Creating pull request\n\nhttps://github.com/o/r/pull/1\n").as_deref(),
            Some("https://github.com/o/r/pull/1")
        );
        assert_eq!(extract_url("no link here"), None);
    }
}

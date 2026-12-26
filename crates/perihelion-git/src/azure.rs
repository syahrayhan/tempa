//! Azure DevOps through the Azure CLI (`az`) and its DevOps extension. What is offered is
//! T3 Code's list: comments and reviews are written on Azure's own pages.
//!
//! `az` keeps its own sign-in. Every call names the organization of the repository, so none
//! reaches another, and nothing that writes is sent twice.

use std::io::Write as _;
use std::path::Path;

use serde_json::{Value, json};

use crate::forge::{Forge, HostSignIn, NewPull, unsupported};
use crate::issues::{IssueAction, IssueChoices, IssueDetail, IssueFilter, IssueInfo, IssueState};
use crate::pr::{PrHost, PullRequestInfo, opt_str, run_cli, run_cli_input};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel, PrState,
    RepoId, ReviewOutcome, Reviewer,
};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::{Posted, ReviewResult, ReviewSubmission};
use crate::publish::NewRepository;
use crate::reactions::IssueReactions;
use crate::{Error, NewIssue, Result, git::Git, git::NETWORK_TIMEOUT};

pub(crate) struct Azure;

const API_VERSION: &str = "7.1";
const INSTALL: &str = "Install the Azure CLI (`az`), then run `az extension add --name \
    azure-devops`.";
const ON_SITE: &str = "Comments and reviews on Azure DevOps are written on its own pages.";
const NO_ISSUES: &str = "Azure DevOps work items are not read here.";
const NO_LABELS: &str = "Labels are changed on Azure DevOps itself.";

/// The organization's address, the project and the repository of `repo`.
struct Place {
    organization: String,
    project: String,
    repository: String,
}

fn place(repo: &RepoId) -> Result<Place> {
    let parts: Vec<&str> = repo.path.split('/').collect();
    let (organization, project, repository) = match parts.as_slice() {
        [org, project, repository] if repo.domain == "dev.azure.com" => (
            format!("https://dev.azure.com/{}", encode(org)),
            project,
            repository,
        ),
        [project, repository] if repo.domain.ends_with(".visualstudio.com") => {
            (format!("https://{}", repo.domain), project, repository)
        }
        _ => return Err(unsupported("That is not an Azure DevOps repository.")),
    };
    Ok(Place {
        organization,
        project: (*project).to_owned(),
        repository: (*repository).to_owned(),
    })
}

/// The page of pull request `number`.
pub(crate) fn web_url(repo: &RepoId, number: u64) -> String {
    let mut parts: Vec<String> = repo.path.split('/').map(encode).collect();
    let repository = parts.pop().unwrap_or_default();
    format!(
        "https://{}/{}/_git/{repository}/pullrequest/{number}",
        repo.domain,
        parts.join("/")
    )
}

/// The web host and `org/project/repo` (or `project/repo` below an organization's own host)
/// of a remote, over the web or `ssh`, with names as they are written, not as a URL has them.
pub(crate) fn address(domain: &str, path: &str) -> Option<(String, String)> {
    let parts: Vec<String> = path.split('/').map(decode).collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let domain = domain.to_ascii_lowercase();
    let (domain, mut names) = match (domain.as_str(), parts.as_slice()) {
        ("ssh.dev.azure.com", ["v3", org, project, repository]) => {
            ("dev.azure.com".to_owned(), vec![*org, project, repository])
        }
        ("vs-ssh.visualstudio.com", ["v3", org, project, repository]) => (
            format!("{}.visualstudio.com", org.to_ascii_lowercase()),
            vec![*project, repository],
        ),
        _ => {
            let names: Vec<&str> = parts
                .iter()
                .copied()
                .filter(|part| !part.eq_ignore_ascii_case("DefaultCollection"))
                .collect();
            let at = names.iter().position(|part| *part == "_git")?;
            let repository = *names.get(at + 1)?;
            let mut before = names[..at].to_vec();
            // A project's first repository has its name, which the address then leaves out.
            let wanted = if domain == "dev.azure.com" { 2 } else { 1 };
            if before.len() + 1 == wanted {
                before.push(repository);
            }
            before.push(repository);
            (domain.clone(), before)
        }
    };
    names.retain(|name| !name.is_empty());
    let wanted = if domain == "dev.azure.com" { 3 } else { 2 };
    let usable = |name: &&str| {
        !name.starts_with('-') && !name.starts_with('@') && !name.chars().any(char::is_control)
    };
    (names.len() == wanted && names.iter().all(usable)).then(|| (domain, names.join("/")))
}

/// `%20` and the like as the letters they stand for.
pub(crate) fn decode(part: &str) -> String {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let coded = (bytes[at] == b'%')
            .then(|| part.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(coded.unwrap_or(bytes[at]));
        at += if coded.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Words of a failed call that leave open whether the change was made.
fn lost(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    [
        "timed out",
        "connection aborted",
        "connectionerror",
        "connection reset",
        "max retries",
        "internal server error",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
    ]
    .iter()
    .any(|words| said.contains(words))
}

/// Runs `az` and reads the JSON it prints; `write` says the call changes something.
fn az(dir: &Path, args: &[&str], write: bool) -> Result<Value> {
    if crate::forge::is_off(PrHost::AzureDevOps) {
        return Err(unsupported(
            "Azure DevOps is switched off in Settings \u{2192} Source control.",
        ));
    }
    let args: Vec<String> = args
        .iter()
        .copied()
        .chain(["--only-show-errors", "--output", "json"])
        .map(str::to_owned)
        .collect();
    let unsure = |why: &str| {
        Error::Unsure(format!(
            "{why} Perihelion couldn't tell whether the change was made, so look at Azure \
             DevOps before you try again."
        ))
    };
    let out = match run_cli_input(dir, "az", &args, None, NETWORK_TIMEOUT) {
        Ok(Some(out)) => out,
        Ok(None) => return Err(unsupported(INSTALL)),
        Err(error) if write => return Err(unsure(&error.to_string())),
        Err(error) => return Err(error),
    };
    if out.code != Some(0) {
        let said: String = out.stderr.trim().chars().take(400).collect();
        if said.contains("az login") {
            return Err(unsupported("Azure CLI is not signed in. Run `az login`."));
        }
        if said.contains("is not in the") && said.contains("command group")
            || said.contains("extension add")
        {
            return Err(unsupported(INSTALL));
        }
        if write && (out.code.is_none() || lost(&said)) {
            return Err(unsure(&said));
        }
        return Err(Error::InvalidInput(format!("az: {said}")));
    }
    if out.stdout.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&out.stdout).map_err(|_| {
        if write {
            unsure("`az` sent an answer that isn't JSON.")
        } else {
            Error::Parse("`az` sent an answer that isn't JSON".to_owned())
        }
    })
}

/// A file `az` reads an argument or a request from, so no text is read as an option.
fn file_of(text: &str) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    Ok(file)
}

/// `az` reads `@path` as the file's contents, and a leading `-` as an option.
fn plain(text: &str, what: &str) -> Result<()> {
    if text.trim().is_empty() {
        Err(Error::InvalidInput(format!("empty {what}")))
    } else if text.starts_with(['@', '-']) {
        Err(Error::InvalidInput(format!(
            "`az` can't take a {what} that starts with `@` or `-`."
        )))
    } else {
        Ok(())
    }
}

/// One read of the `git` area through `az devops invoke`.
fn invoke(dir: &Path, repo: &RepoId, resource: &str, route: &[String]) -> Result<Value> {
    let place = place(repo)?;
    let project = format!("project={}", place.project);
    let repository = format!("repositoryId={}", place.repository);
    let mut args = vec![
        "devops",
        "invoke",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--area",
        "git",
        "--resource",
        resource,
        "--api-version",
        API_VERSION,
        "--route-parameters",
        &project,
        &repository,
    ];
    args.extend(route.iter().map(String::as_str));
    az(dir, &args, false)
}

fn show(dir: &Path, repo: &RepoId, number: u64) -> Result<Value> {
    let place = place(repo)?;
    let id = number.to_string();
    let args = [
        "repos",
        "pr",
        "show",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--id",
        &id,
    ];
    let pull = az(dir, &args, false).map_err(|error| match error {
        Error::InvalidInput(said) if said.contains("TF401180") => Error::PrNotFound(number),
        error => error,
    })?;
    // A number of another repository of the organization is not this page's.
    let name = opt_str(&pull["repository"], "name");
    if !name.is_empty() && !name.eq_ignore_ascii_case(&place.repository) {
        return Err(Error::PrNotFound(number));
    }
    Ok(pull)
}

fn update(dir: &Path, repo: &RepoId, number: u64, change: &[&str]) -> Result<()> {
    let place = place(repo)?;
    let id = number.to_string();
    let mut args = vec![
        "repos",
        "pr",
        "update",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--id",
        &id,
    ];
    args.extend_from_slice(change);
    az(dir, &args, true).map(drop)
}

fn list(dir: &Path, repo: &RepoId, filter: &[&str]) -> Result<Vec<Value>> {
    let place = place(repo)?;
    let mut args = vec![
        "repos",
        "pr",
        "list",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--project",
        &place.project,
        "--repository",
        &place.repository,
    ];
    args.extend_from_slice(filter);
    Ok(az(dir, &args, false)?
        .as_array()
        .cloned()
        .unwrap_or_default())
}

fn branch_of(v: &Value, key: &str) -> String {
    let name = opt_str(v, key);
    name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned()
}

fn info(repo: &RepoId, v: &Value) -> Result<PullRequestInfo> {
    let number = v["pullRequestId"]
        .as_u64()
        .ok_or_else(|| Error::Parse("a pull request without a number".to_owned()))?;
    let state = match v["status"].as_str() {
        Some("completed") => "MERGED",
        Some("abandoned") => "CLOSED",
        _ => "OPEN",
    };
    Ok(PullRequestInfo {
        host: PrHost::AzureDevOps,
        number,
        title: opt_str(v, "title"),
        url: web_url(repo, number),
        state: state.to_owned(),
        is_draft: v["isDraft"] == true,
        head_branch: branch_of(v, "sourceRefName"),
        base_branch: branch_of(v, "targetRefName"),
        head_sha: opt_str(&v["lastMergeSourceCommit"], "commitId"),
        ended_at: opt_str(v, "closedDate"),
    })
}

/// The name `az` takes for a person again.
fn who(v: &Value) -> String {
    ["uniqueName", "displayName"]
        .iter()
        .map(|key| opt_str(v, key))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "ghost".to_owned())
}

fn outcome(vote: i64) -> Option<ReviewOutcome> {
    match vote {
        5.. => Some(ReviewOutcome::Approved),
        ..0 => Some(ReviewOutcome::ChangesRequested),
        _ => None,
    }
}

fn reviewers(v: &Value) -> Vec<Reviewer> {
    v["reviewers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|reviewer| Reviewer {
            login: who(reviewer),
            outcome: outcome(reviewer["vote"].as_i64().unwrap_or(0)),
            stale: false,
        })
        .collect()
}

const BUILD_POLICY: &str = "0609b952-1397-4640-95ec-e00a01b2c241";
const STATUS_POLICY: &str = "cbdc66da-9728-4af8-aada-9a5a32e4a226";
const STRATEGY_POLICY: &str = "fa4e907d-c16b-4a4c-9dfa-4916e5d171ab";
const PER_PAGE: usize = 100;

/// Every policy evaluation of a pull request.
fn policies(dir: &Path, repo: &RepoId, number: u64) -> Result<Vec<Value>> {
    let place = place(repo)?;
    let id = number.to_string();
    let top = PER_PAGE.to_string();
    let mut all = Vec::new();
    for page in 0..crate::rest::PAGES {
        let skip = (page * PER_PAGE).to_string();
        let args = [
            "repos",
            "pr",
            "policy",
            "list",
            "--detect",
            "false",
            "--organization",
            &place.organization,
            "--id",
            &id,
            "--top",
            &top,
            "--skip",
            &skip,
        ];
        let found = az(dir, &args, false)?;
        let found = found.as_array().cloned().unwrap_or_default();
        let more = found.len() == PER_PAGE;
        all.extend(found);
        if !more {
            return Ok(all);
        }
    }
    Err(unsupported(
        "This pull request has too many policies to read.",
    ))
}

fn in_force(configuration: &Value) -> bool {
    configuration["isEnabled"] != false && configuration["isDeleted"] != true
}

fn type_is(configuration: &Value, id: &str) -> bool {
    opt_str(&configuration["type"], "id").eq_ignore_ascii_case(id)
}

/// The builds and statuses among the policies. The other kinds wait on people, so they would
/// read as checks that never end.
fn checks(policies: &[Value], draft: bool) -> Vec<DetailCheck> {
    policies
        .iter()
        .filter_map(|p| {
            let configuration = &p["configuration"];
            let context = &p["context"];
            let kind = [BUILD_POLICY, STATUS_POLICY];
            if !kind.iter().any(|id| type_is(configuration, id)) || !in_force(configuration) {
                return None;
            }
            let state = opt_str(p, "status").to_ascii_lowercase();
            let build = context["buildId"].as_u64();
            // A build held back on a draft would never finish.
            if draft && state == "queued" && build.is_none() {
                return None;
            }
            let waits_for_someone = context["isExpired"] == true
                || configuration["settings"]["manualQueueOnly"] == true;
            let status = match state.as_str() {
                "approved" => CheckStatus::Success,
                "rejected" | "broken" => CheckStatus::Failure,
                "notapplicable" => CheckStatus::Neutral,
                // Only a blocking build holds the pull request; an optional one never runs.
                "queued" if waits_for_someone && configuration["isBlocking"] != true => {
                    CheckStatus::Neutral
                }
                _ => CheckStatus::Pending,
            };
            let settings = &configuration["settings"];
            let name = [
                &settings["displayName"],
                &settings["defaultDisplayName"],
                &context["buildDefinitionName"],
                &settings["statusName"],
                &configuration["type"]["displayName"],
            ]
            .into_iter()
            .find_map(Value::as_str)
            .unwrap_or("Policy")
            .to_owned();
            let link = build
                .zip(opt_str(configuration, "url").split_once("/_apis/"))
                .map(|(build, (project, _))| format!("{project}/_build/results?buildId={build}"))
                .unwrap_or_default();
            Some(DetailCheck { name, status, link })
        })
        .collect()
}

/// The merge strategies a blocking policy leaves out.
fn forbidden(policies: &[Value]) -> Vec<&'static str> {
    const ALL: [(&str, &str); 4] = [
        ("noFastForward", "allowNoFastForward"),
        ("squash", "allowSquash"),
        ("rebase", "allowRebase"),
        ("rebaseMerge", "allowRebaseMerge"),
    ];
    policies
        .iter()
        .map(|p| &p["configuration"])
        .filter(|c| type_is(c, STRATEGY_POLICY) && c["isBlocking"] == true && in_force(c))
        .flat_map(|c| {
            let out: Vec<&str> = ALL
                .iter()
                .filter(|(_, key)| c["settings"][*key] != true)
                .map(|(strategy, _)| *strategy)
                .collect();
            // A policy that allows nothing is in a form not known here.
            if out.len() == ALL.len() {
                Vec::new()
            } else {
                out
            }
        })
        .collect()
}

/// Sends `body` to the pull request itself. For `pullRequests`, `az devops invoke` always picks
/// the project's route, which only reads, so the repository's route reaches the rest.
fn patch_pull(dir: &Path, repo: &RepoId, number: u64, body: &Value) -> Result<()> {
    let place = place(repo)?;
    let project = format!("project={}", place.project);
    let repository = format!("repositoryId={}/pullRequests/{number}", place.repository);
    let file = file_of(&body.to_string())?;
    let path = file.path().to_string_lossy().into_owned();
    let args = [
        "devops",
        "invoke",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--area",
        "git",
        "--resource",
        "repositories",
        "--api-version",
        API_VERSION,
        "--route-parameters",
        &project,
        &repository,
        "--http-method",
        "PATCH",
        "--in-file",
        &path,
    ];
    az(dir, &args, true).map(drop)
}

/// The completion options already set, which an update replaces as a whole, with `strategy`.
fn completion(pull: &Value, strategy: &str) -> Value {
    let mut options = pull["completionOptions"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    options.retain(|_, value| !value.is_null());
    options.insert("mergeStrategy".to_owned(), strategy.into());
    Value::Object(options)
}

fn mergeability(pull: &Value) -> Mergeability {
    match opt_str(pull, "mergeStatus").to_ascii_lowercase().as_str() {
        "succeeded" => Mergeability::Mergeable,
        "conflicts" | "failure" | "rejectedbypolicy" => Mergeability::Conflicting,
        _ => Mergeability::Unknown,
    }
}

/// The conversations: on a file as threads, the rest as comments. Read only.
fn conversation(threads: &Value, url: &str) -> (Vec<PrThread>, Vec<PrNote>) {
    let mut on_files = Vec::new();
    let mut plain = Vec::new();
    for thread in threads["value"].as_array().into_iter().flatten() {
        if thread["isDeleted"] == true {
            continue;
        }
        let id = thread["id"].as_u64().unwrap_or(0);
        let notes: Vec<PrNote> = thread["comments"]
            .as_array()
            .into_iter()
            .flatten()
            // Azure writes its own events into the conversation.
            .filter(|c| c["isDeleted"] != true && c["commentType"] != "system")
            .filter(|c| !opt_str(c, "content").trim().is_empty())
            .filter(|c| !opt_str(c, "publishedDate").is_empty())
            .map(|c| PrNote {
                id: format!("{id}.{}", c["id"].as_u64().unwrap_or(0)),
                author: who(&c["author"]),
                is_bot: false,
                trusted: false,
                body: opt_str(c, "content"),
                url: format!("{url}?discussionId={id}"),
                at: opt_str(c, "publishedDate"),
            })
            .collect();
        if notes.is_empty() {
            continue;
        }
        let context = &thread["threadContext"];
        let path = opt_str(context, "filePath");
        if path.is_empty() {
            plain.extend(notes);
            continue;
        }
        let line = |key: &str| {
            context[key]["line"]
                .as_u64()
                .and_then(|line| u32::try_from(line).ok())
        };
        let (line, old_side) = match (line("rightFileStart"), line("leftFileStart")) {
            (Some(new), _) => (Some(new), false),
            (None, Some(old)) => (Some(old), true),
            (None, None) => (None, false),
        };
        on_files.push(PrThread {
            id: id.to_string(),
            path: path.trim_start_matches('/').to_owned(),
            line,
            old_side,
            resolved: !matches!(thread["status"].as_str(), Some("active" | "pending") | None),
            outdated: false,
            notes,
        });
    }
    (on_files, plain)
}

/// Who `az` is signed in as. A token sign-in has no account, so the extension is then asked
/// whose pull requests are "mine".
fn viewer_name(dir: &Path, repo: &RepoId) -> Result<String> {
    let account = az(dir, &["account", "show", "--query", "user.name"], false);
    if let Some(name) = account.as_ref().ok().and_then(Value::as_str) {
        return Ok(name.to_owned());
    }
    let mine = list(
        dir,
        repo,
        &["--creator", "me", "--status", "all", "--top", "1"],
    )?;
    mine.first()
        .map(|pull| who(&pull["createdBy"]))
        .ok_or_else(|| unsupported("`az` does not say who is signed in. Run `az login`."))
}

/// Who `az` is signed in as, for Settings.
pub(crate) fn sign_in() -> HostSignIn {
    let dir = std::env::temp_dir();
    let args = ["account", "show", "--output", "json", "--only-show-errors"].map(str::to_owned);
    match run_cli_input(&dir, "az", &args, None, NETWORK_TIMEOUT) {
        Ok(None) => HostSignIn::Missing,
        Ok(Some(out)) if out.code == Some(0) => {
            let account: Value = serde_json::from_str(&out.stdout).unwrap_or_default();
            HostSignIn::SignedIn(vec![opt_str(&account["user"], "name")])
        }
        Ok(Some(_)) => HostSignIn::SignedOut,
        Err(error) => HostSignIn::Unknown(error.to_string()),
    }
}

/// The organization of `az devops configure`, which a `project/repository` is created in.
pub(crate) fn publish_server() -> Result<String> {
    let args = ["devops", "configure", "--list"].map(str::to_owned);
    let out = run_cli(&std::env::temp_dir(), "az", &args)?
        .filter(|out| out.code == Some(0))
        .ok_or_else(|| unsupported(INSTALL))?;
    let organization = out
        .stdout
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "organization")
        .map(|(_, value)| value.trim().trim_end_matches('/'))
        .filter(|url| organization_url(url));
    organization.map(str::to_owned).ok_or_else(|| {
        unsupported(
            "Give the repository's full address, or set your organization with `az devops \
             configure --defaults organization=https://dev.azure.com/<organization>`.",
        )
    })
}

/// `https://dev.azure.com/<organization>` or `https://<organization>.visualstudio.com`.
fn organization_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let plain = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    match rest.split_once('/') {
        Some(("dev.azure.com", organization)) => plain(organization),
        None => rest.ends_with(".visualstudio.com") && plain(rest),
        _ => false,
    }
}

impl Forge for Azure {
    /// The project's permissions decide who sees it; `az` has no visibility to pass.
    fn create_repository(&self, dir: &Path, name: &str, _private: bool) -> Result<NewRepository> {
        // A full address names the organization; else `az` takes its configured one.
        let (organization, project, repository) = if name.contains("://") {
            let rest = name.split_once("://").map_or(name, |(_, rest)| rest);
            let (domain, path) = rest
                .split_once('/')
                .ok_or_else(|| unsupported("That is not an Azure DevOps repository."))?;
            let domain = domain.rsplit_once('@').map_or(domain, |(_, domain)| domain);
            let (domain, path) = address(domain, path.trim_matches('/'))
                .ok_or_else(|| unsupported("That is not an Azure DevOps repository."))?;
            let place = place(&RepoId {
                host: PrHost::AzureDevOps,
                domain,
                path,
            })?;
            (Some(place.organization), place.project, place.repository)
        } else {
            let (project, repository) = name
                .split_once('/')
                .ok_or_else(|| unsupported("Use project/repository."))?;
            (None, project.to_owned(), repository.to_owned())
        };
        plain(&project, "project name")?;
        plain(&repository, "repository name")?;
        // Joined, so no value is read as an option of its own.
        let (name, project) = (
            format!("--name={repository}"),
            format!("--project={project}"),
        );
        let mut args = vec!["repos", "create", "--detect", "true", &name, &project];
        if let Some(organization) = &organization {
            args.extend(["--organization", organization]);
        }
        let v = az(dir, &args, true)?;
        Ok(NewRepository {
            web_url: opt_str(&v, "webUrl"),
            https_url: opt_str(&v, "remoteUrl"),
            ssh_url: opt_str(&v, "sshUrl"),
        })
    }

    fn default_branch(&self, dir: &Path, repo: &RepoId) -> Result<String> {
        let place = place(repo)?;
        let args = [
            "repos",
            "show",
            "--detect",
            "false",
            "--organization",
            &place.organization,
            "--project",
            &place.project,
            "--repository",
            &place.repository,
        ];
        let found = az(dir, &args, false)?;
        Some(branch_of(&found, "defaultBranch"))
            .filter(|name| !name.is_empty())
            .ok_or_else(|| unsupported("The repository names no default branch."))
    }

    fn branch_pr(
        &self,
        dir: &Path,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<PullRequestInfo>> {
        plain(branch, "branch")?;
        let found = list(
            dir,
            repo,
            &["--source-branch", branch, "--status", "all", "--top", "20"],
        )?;
        // An open one wins over one that is over; a fork's branch of the same name is not it.
        let mine: Vec<&Value> = found.iter().filter(|p| p["forkSource"].is_null()).collect();
        mine.iter()
            .find(|p| p["status"] == "active")
            .or_else(|| mine.first())
            .map(|p| info(repo, p))
            .transpose()
    }

    fn pr_info(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PullRequestInfo> {
        info(repo, &show(dir, repo, number)?)
    }

    fn rows(
        &self,
        dir: &Path,
        repo: &RepoId,
        state: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PrRow>> {
        let status = match state {
            "open" => "active",
            "merged" => "completed",
            "closed" => "abandoned",
            "all" => "all",
            _ => return Err(unsupported("unknown state")),
        };
        // `az` has no search, so the titles read are what is searched.
        let query = query.trim().to_lowercase();
        let top = if query.is_empty() {
            limit.to_string()
        } else {
            "200".to_owned()
        };
        list(dir, repo, &["--status", status, "--top", &top])?
            .iter()
            .filter(|p| opt_str(p, "title").to_lowercase().contains(&query))
            .take(limit)
            .map(|p| {
                let reviewers = reviewers(p);
                Ok(PrRow {
                    info: info(repo, p)?,
                    author: who(&p["createdBy"]),
                    labels: Vec::new(),
                    review: None,
                    checks: None,
                    conflicting: mergeability(p) == Mergeability::Conflicting,
                    review_requests: reviewers
                        .into_iter()
                        .filter(|r| r.outcome.is_none())
                        .map(|r| r.login)
                        .collect(),
                    created_at: opt_str(p, "creationDate"),
                    updated_at: opt_str(p, "creationDate"),
                    additions: 0,
                    deletions: 0,
                })
            })
            .collect()
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        if !new.from.same(repo) {
            return Err(unsupported(
                "Open a pull request from a fork on Azure DevOps itself.",
            ));
        }
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        plain(new.title, "title")?;
        plain(new.head, "branch")?;
        plain(&base, "branch")?;
        let place = place(repo)?;
        let body = file_of(new.body)?;
        let description = format!("@{}", body.path().display());
        let args = [
            "repos",
            "pr",
            "create",
            "--detect",
            "false",
            "--organization",
            &place.organization,
            "--project",
            &place.project,
            "--repository",
            &place.repository,
            "--source-branch",
            new.head,
            "--target-branch",
            &base,
            "--title",
            new.title,
            "--description",
            &description,
            "--draft",
            if new.draft { "true" } else { "false" },
        ];
        let made = az(dir, &args, true)?;
        made["pullRequestId"]
            .as_u64()
            .map(|number| web_url(repo, number))
            .ok_or_else(|| {
                Error::Unsure("Azure DevOps opened the pull request but named none.".to_owned())
            })
    }

    fn detail(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let pull = show(dir, repo, number)?;
        let info = info(repo, &pull)?;
        let open_now = info.state == "OPEN";
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        // Unread policies hide nothing: Azure still refuses what they forbid.
        let found = policies(dir, repo, number);
        let checks_truncated = found.is_err();
        let found = found.unwrap_or_default();
        let checks = checks(&found, info.is_draft);
        let forbidden = forbidden(&found);
        let out = |strategy: &str| forbidden.contains(&strategy);
        let merge_methods = [
            (MergeMethod::Merge, out("noFastForward")),
            (MergeMethod::Squash, out("squash")),
            // Azure has a rebase with and one without a merge commit.
            (MergeMethod::Rebase, out("rebase") && out("rebaseMerge")),
        ]
        .into_iter()
        .filter(|(_, out)| !out)
        .map(|(method, _)| method)
        .collect();
        let route = [format!("pullRequestId={number}")];
        let raw = invoke(dir, repo, "pullRequestCommits", &route)?;
        let mut commits: Vec<PrCommit> = raw["value"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| PrCommit {
                oid: opt_str(c, "commitId"),
                subject: opt_str(c, "comment")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                author: opt_str(&c["author"], "name"),
                at: opt_str(&c["author"], "date"),
            })
            .collect();
        commits.sort_by(|a, b| a.at.cmp(&b.at));
        // `pr show` names no labels.
        let read = invoke(dir, repo, "pullRequestLabels", &route);
        let labels = read.map_or_else(|_| pull["labels"].clone(), |read| read["value"].clone());
        let reviewers = reviewers(&pull);
        let strategy = opt_str(&pull["completionOptions"], "mergeStrategy");
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            is_private: pull["repository"]["project"]["visibility"] != "public",
            body: opt_str(&pull, "description"),
            author: who(&pull["createdBy"]),
            viewer: viewer_name(dir, repo).unwrap_or_default(),
            created_at: opt_str(&pull, "creationDate"),
            updated_at: Some(info.ended_at.clone())
                .filter(|at| !at.is_empty())
                .unwrap_or_else(|| opt_str(&pull, "creationDate")),
            merged_at: (state == PrState::Merged).then(|| info.ended_at.clone()),
            closed_at: (state == PrState::Closed).then(|| info.ended_at.clone()),
            is_fork: !pull["forkSource"].is_null(),
            additions: 0,
            deletions: 0,
            changed_files: 0,
            labels: labels
                .as_array()
                .into_iter()
                .flatten()
                .map(|label| PrLabel {
                    name: opt_str(label, "name"),
                    color: None,
                })
                .collect(),
            // As T3 Code: a vote may be of an earlier push, so it decides nothing here.
            decision: None,
            reviewers,
            mergeable: if open_now {
                mergeability(&pull)
            } else {
                Mergeability::Unknown
            },
            behind_base: false,
            checks,
            checks_truncated,
            commits,
            commits_truncated: false,
            auto_merge: (open_now && !pull["autoCompleteSetBy"].is_null()).then(|| match strategy
                .to_ascii_lowercase()
                .as_str()
            {
                "squash" => MergeMethod::Squash,
                "rebase" | "rebasemerge" => MergeMethod::Rebase,
                "" if pull["completionOptions"]["squashMerge"] == true => MergeMethod::Squash,
                _ => MergeMethod::Merge,
            }),
            can_auto_merge: open_now && !info.is_draft,
            merge_methods,
            // Azure says nothing of permission here; it refuses what is not allowed.
            can_write: true,
            workflows_waiting: 0,
            info,
        })
    }

    fn activity(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let pull = show(dir, repo, number)?;
        let route = [format!("pullRequestId={number}")];
        let found = invoke(dir, repo, "pullRequestThreads", &route)?;
        let url = web_url(repo, number);
        let (threads, comments) = conversation(&found, &url);
        let reviews = reviewers(&pull)
            .into_iter()
            .filter(|r| r.outcome.is_some())
            .map(|r| PrReview {
                note: PrNote {
                    id: format!("review:{}", r.login),
                    author: r.login,
                    is_bot: false,
                    trusted: false,
                    body: String::new(),
                    url: url.clone(),
                    at: opt_str(&pull, "creationDate"),
                },
                outcome: r.outcome,
                commit: None,
            })
            .collect();
        Ok(PrActivity {
            threads,
            comments,
            reviews,
            truncated: false,
        })
    }

    /// Azure's API has no patch, so the checkout's own `git` writes it from the two commits.
    fn diff(&self, dir: &Path, repo: &RepoId, number: u64, commit: Option<&str>) -> Result<PrDiff> {
        let pull = show(dir, repo, number)?;
        let head = opt_str(&pull["lastMergeSourceCommit"], "commitId");
        let base = opt_str(&pull["lastMergeTargetCommit"], "commitId");
        let range = match commit {
            Some(sha) => format!("{sha}^!"),
            None => {
                crate::pr_actions::check_sha(&head)?;
                crate::pr_actions::check_sha(&base)?;
                format!("{base}...{head}")
            }
        };
        // Deleted branches and forks can't be fetched by name; what is here may still do.
        let remote = crate::pr_checkout::remote_of(dir, repo)?;
        for key in ["sourceRefName", "targetRefName"] {
            let _ = Git::new(dir, ["fetch", "--no-tags", "--"])
                .arg(&remote)
                .arg(opt_str(&pull, key))
                .timeout(NETWORK_TIMEOUT)
                .run();
        }
        let patch = Git::new(
            dir,
            ["diff", "--no-ext-diff", "--no-textconv", "--no-color"],
        )
        .args(&["--src-prefix=a/", "--dst-prefix=b/"])
        .arg(&range)
        .arg("--")
        .run()
        .map_err(|_| {
            unsupported("The commits of this pull request can't be fetched to this checkout.")
        })?
        .text();
        Ok(PrDiff {
            patch: format!("{patch}\n"),
            head: commit.map_or(head, str::to_owned),
            partial: false,
            omitted: Vec::new(),
        })
    }

    fn fork_head(&self, _repo: &RepoId, _number: u64) -> Result<(Option<String>, String)> {
        Err(unsupported(
            "Check a fork's pull request out from the fork itself on Azure DevOps.",
        ))
    }

    fn viewer(&self, dir: &Path, repo: &RepoId) -> Result<String> {
        viewer_name(dir, repo)
    }

    fn change(&self, dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        // Reading first also refuses a number of another repository.
        let pull = show(dir, repo, number)?;
        let head = opt_str(&pull["lastMergeSourceCommit"], "commitId");
        let unchanged = |seen: &str| {
            if head == seen {
                Ok(())
            } else {
                Err(Error::InvalidInput(format!(
                    "#{number} has new commits; refresh it first"
                )))
            }
        };
        // A policy that forbids the plain rebase leaves the one with a merge commit.
        let strategy = |method: &MergeMethod| match method {
            MergeMethod::Squash => "squash",
            MergeMethod::Merge | MergeMethod::FastForward => "noFastForward",
            MergeMethod::Rebase => {
                let found = policies(dir, repo, number).unwrap_or_default();
                let out = forbidden(&found);
                if out.contains(&"rebase") && !out.contains(&"rebaseMerge") {
                    "rebaseMerge"
                } else {
                    "rebase"
                }
            }
        };
        match action {
            PrAction::Merge { method, head: seen } => {
                unchanged(seen)?;
                // Azure completes only the commit named here.
                let body = json!({
                    "status": "completed",
                    "lastMergeSourceCommit": { "commitId": seen },
                    "completionOptions": completion(&pull, strategy(method)),
                });
                patch_pull(dir, repo, number, &body)
            }
            PrAction::EnableAutoMerge { method, head: seen } => {
                unchanged(seen)?;
                // The strategy is set on its own first: `pr update` can only say squash or not,
                // which Azure ignores once a strategy is set. Without it, it leaves that alone.
                let options = completion(&pull, strategy(method));
                patch_pull(dir, repo, number, &json!({ "completionOptions": options }))?;
                update(dir, repo, number, &["--auto-complete", "true"])
            }
            PrAction::DisableAutoMerge => update(dir, repo, number, &["--auto-complete", "false"]),
            PrAction::Ready => update(dir, repo, number, &["--draft", "false"]),
            PrAction::Draft => update(dir, repo, number, &["--draft", "true"]),
            PrAction::Close => update(dir, repo, number, &["--status", "abandoned"]),
            PrAction::Reopen => update(dir, repo, number, &["--status", "active"]),
            PrAction::SetTitle(title) => {
                plain(title, "title")?;
                update(dir, repo, number, &["--title", title])
            }
            PrAction::SetBody(text) => {
                let file = file_of(text)?;
                let description = format!("@{}", file.path().display());
                update(dir, repo, number, &["--description", &description])
            }
            PrAction::AskReview(name) | PrAction::UnaskReview(name) => {
                plain(name, "reviewer")?;
                let verb = match action {
                    PrAction::AskReview(_) => "add",
                    _ => "remove",
                };
                let place = place(repo)?;
                let id = number.to_string();
                let args = [
                    "repos",
                    "pr",
                    "reviewer",
                    verb,
                    "--detect",
                    "false",
                    "--organization",
                    &place.organization,
                    "--id",
                    &id,
                    "--reviewers",
                    name,
                ];
                az(dir, &args, true).map(drop)
            }
            PrAction::AddLabel(_) | PrAction::RemoveLabel(_) => Err(unsupported(NO_LABELS)),
            PrAction::Comment(_) | PrAction::Approve { .. } => Err(unsupported(ON_SITE)),
            _ => Err(unsupported("Perihelion can't do this on Azure DevOps.")),
        }
    }

    fn review(
        &self,
        _: &Path,
        _: &RepoId,
        _: u64,
        _: &ReviewSubmission,
        _: &mut ReviewResult,
        _: &mut dyn FnMut(Posted),
    ) -> Result<()> {
        Err(unsupported(ON_SITE))
    }

    fn collaborators(&self, _: &Path, _: &RepoId) -> Result<(Vec<String>, bool)> {
        Ok((Vec::new(), false))
    }

    fn labels(&self, _: &Path, _: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        Ok((Vec::new(), false))
    }

    fn reactions(&self, _: &Path, _: &RepoId, _: u64, _: bool) -> Result<IssueReactions> {
        Err(unsupported(
            "Perihelion does not read reactions on Azure DevOps.",
        ))
    }

    fn issues(
        &self,
        _: &Path,
        _: &RepoId,
        _: IssueState,
        _: &str,
        _: &IssueFilter,
        _: usize,
    ) -> Result<Vec<IssueInfo>> {
        Err(unsupported(NO_ISSUES))
    }

    fn issue(&self, _: &Path, _: &RepoId, _: u64) -> Result<IssueDetail> {
        Err(unsupported(NO_ISSUES))
    }

    fn change_issue(&self, _: &Path, _: &RepoId, _: u64, _: &IssueAction) -> Result<()> {
        Err(unsupported(NO_ISSUES))
    }

    fn create_issue(&self, _: &Path, _: &RepoId, _: &NewIssue) -> Result<IssueInfo> {
        Err(unsupported(NO_ISSUES))
    }

    fn issue_choices(&self, _: &Path, _: &RepoId) -> Result<IssueChoices> {
        Err(unsupported(NO_ISSUES))
    }
}

#[cfg(test)]
mod tests;

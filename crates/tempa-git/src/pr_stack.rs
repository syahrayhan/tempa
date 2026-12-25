//! GitHub stacks: pull requests the host keeps as one chain, each based on the one below.
//! Merging and rebasing act only on the heads the reader was shown: the stack is read again
//! first, and a rewritten branch is pushed with a lease on the shown commit.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::git::{Git, LONG_TIMEOUT, NETWORK_TIMEOUT, absolute};
use crate::pr::{CLI_TIMEOUT, PrHost, opt_str, parse_json, run_cli_with_timeout};
use crate::pr_actions::{CliCall, check_sha, run_call};
use crate::pr_detail::{MergeMethod, RepoId, read_cli};
use crate::{Error, Result, is_protected_branch};

/// How long a merge GitHub works on in the background is waited for.
const MERGE_WAIT: Duration = Duration::from_secs(5 * 60);

const CHANGED: &str = "The stack changed. Refresh it before trying again.";
const UNSUPPORTED: &str = "This operation is not supported for this stack.";
const UNREADABLE: &str = "GitHub returned an unreadable stack operation response.";
const MERGE_REFUSED: &str = "GitHub refused the stack merge. Check the stack's branch rules and \
                             merge requirements. Nothing was merged.";
const STILL_MERGING: &str = "The merge is still running on GitHub. Check its status there before \
                             submitting another request.";
const NO_ACCESS: &str = "You cannot update every branch in this stack. Check write access and \
                         fork maintainer permissions before retrying. Nothing was rebased.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackLayer {
    pub number: u64,
    /// Empty when the host did not say.
    pub title: String,
    pub branch: String,
    /// The head commit, empty when the host did not say.
    pub head: String,
    pub state: LayerState,
    pub draft: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrStack {
    pub number: u64,
    /// The branch the bottom layer merges into.
    pub base: String,
    /// Bottom first.
    pub layers: Vec<StackLayer>,
}

/// Where a pull request sits in its stack, for a list row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackPlace {
    pub number: u64,
    /// One-based, counted from the bottom.
    pub position: usize,
    pub size: usize,
}

impl PrStack {
    /// The one-based place of `number`, counted from the bottom.
    pub fn position(&self, number: u64) -> Option<usize> {
        self.layers
            .iter()
            .position(|layer| layer.number == number)
            .map(|ix| ix + 1)
    }

    /// What merging through `number` merges: it and every layer below that is not merged yet.
    pub fn merge_layers(&self, number: u64) -> Vec<&StackLayer> {
        let through = self.position(number).unwrap_or(0);
        self.layers[..through]
            .iter()
            .filter(|layer| layer.state != LayerState::Merged)
            .collect()
    }

    /// What rebasing the stack rewrites.
    pub fn unmerged(&self) -> Vec<&StackLayer> {
        self.layers
            .iter()
            .filter(|layer| layer.state != LayerState::Merged)
            .collect()
    }

    pub fn can_merge_through(&self, number: u64) -> bool {
        let layers = self.merge_layers(number);
        layers.last().is_some_and(|top| top.number == number)
            && layers.iter().all(|layer| {
                layer.state == LayerState::Open && !layer.draft && !layer.head.is_empty()
            })
    }

    pub fn can_rebase(&self) -> bool {
        let layers = self.unmerged();
        !layers.is_empty()
            && layers
                .iter()
                .all(|layer| layer.state == LayerState::Open && !layer.head.is_empty())
    }
}

/// Host text on one line, without control or direction-changing characters.
fn shown(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

fn parse_stack(stack: &Value) -> Result<PrStack> {
    let unreadable = || Error::Parse(UNREADABLE.into());
    let number = |value: &Value| value.get("number").and_then(Value::as_u64);
    let base = stack.get("base").ok_or_else(unreadable)?;
    let base = base
        .as_str()
        .map_or_else(|| opt_str(base, "ref"), str::to_owned);
    let layers = stack
        .get("pull_requests")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?
        .iter()
        .map(|pr| {
            let head = pr.get("head").ok_or_else(unreadable)?;
            let sha = opt_str(head, "sha");
            if !sha.is_empty() {
                check_sha(&sha)?;
            }
            let merged = !opt_str(pr, "merged_at").is_empty();
            Ok(StackLayer {
                number: number(pr).ok_or_else(unreadable)?,
                title: shown(&opt_str(pr, "title")),
                branch: shown(&opt_str(head, "ref")),
                head: sha,
                state: match opt_str(pr, "state").to_ascii_lowercase().as_str() {
                    _ if merged => LayerState::Merged,
                    "merged" => LayerState::Merged,
                    "closed" => LayerState::Closed,
                    _ => LayerState::Open,
                },
                draft: pr.get("draft").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(PrStack {
        number: number(stack).ok_or_else(unreadable)?,
        base: shown(&base),
        layers,
    })
}

/// `gh api` of a stack path; `None` on a 404, which a host or repository without stacks answers.
fn stack_api(dir: &Path, repo: &RepoId, path: &str) -> Result<Option<Value>> {
    let args = ["api", "--hostname", &repo.domain, path].map(String::from);
    let out = run_cli_with_timeout(dir, "gh", &args, CLI_TIMEOUT)?
        .ok_or_else(|| Error::InvalidInput("`gh` CLI not found on PATH".into()))?;
    if out.code == Some(0) {
        parse_json(&out.stdout).map(Some)
    } else if out.stderr.contains("HTTP 404") {
        Ok(None)
    } else {
        Err(crate::pr::cli_failed("gh", "api", &out))
    }
}

/// The GitHub stack `number` belongs to, `None` when it is in none or the host has no stacks.
///
/// # Errors
/// When `gh` is missing or fails, or answers something else than a stack.
pub fn pr_stack(dir: &Path, repo: &RepoId, number: u64) -> Result<Option<PrStack>> {
    if repo.host != PrHost::GitHub {
        return Ok(None);
    }
    let dir = absolute(dir)?;
    let base = format!("repos/{}/stacks", repo.path);
    let Some(found) = stack_api(&dir, repo, &format!("{base}?pull_request={number}"))? else {
        return Ok(None);
    };
    let found = found
        .as_array()
        .ok_or_else(|| Error::Parse(UNREADABLE.into()))?;
    let Some(first) = found.first() else {
        return Ok(None);
    };
    let of = first
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::Parse(UNREADABLE.into()))?;
    // The listing has no titles.
    let full = stack_api(&dir, repo, &format!("{base}/{of}"))?;
    parse_stack(full.as_ref().unwrap_or(first)).map(Some)
}

fn graphql(dir: &Path, repo: &RepoId, number: u64, fields: &str) -> Result<Value> {
    let (owner, name) = repo.path.split_once('/').unwrap_or_default();
    let query = format!(
        "query=query($owner:String!,$name:String!){{repository(owner:$owner,name:$name){{{fields}}}}}"
    );
    let answer = read_cli(
        dir,
        "gh",
        &[
            "api",
            "--hostname",
            &repo.domain,
            "graphql",
            "-f",
            &query,
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
        ],
        number,
    )?;
    let answer = parse_json(&answer)?;
    answer
        .pointer("/data/repository")
        .filter(|repository| !repository.is_null())
        .cloned()
        .ok_or_else(|| Error::Parse(UNREADABLE.into()))
}

/// The places of those of `numbers` that are in a stack. Only github.com is asked.
///
/// # Errors
/// When `gh` is missing or fails.
pub fn pr_stack_places(
    dir: &Path,
    repo: &RepoId,
    numbers: &[u64],
) -> Result<HashMap<u64, StackPlace>> {
    if repo.host != PrHost::GitHub || !repo.domain.eq_ignore_ascii_case("github.com") {
        return Ok(HashMap::new());
    }
    let Some(&first) = numbers.first() else {
        return Ok(HashMap::new());
    };
    let fields: String = numbers
        .iter()
        .map(|n| {
            format!("p{n}:pullRequest(number:{n}){{stack{{number size}}stackEntry{{position}}}} ")
        })
        .collect();
    let repository = graphql(&absolute(dir)?, repo, first, &fields)?;
    Ok(numbers
        .iter()
        .filter_map(|n| {
            let at = |path: &str| repository.pointer(&format!("/p{n}{path}"))?.as_u64();
            let small = |path| usize::try_from(at(path)?).ok();
            Some((
                *n,
                StackPlace {
                    number: at("/stack/number")?,
                    position: small("/stackEntry/position")?,
                    size: small("/stack/size")?,
                },
            ))
        })
        .collect())
}

/// Refuses unless `now` still holds exactly the `shown` heads, all open.
fn same_heads(now: &[&StackLayer], shown: &[(u64, String)], nothing: &str) -> Result<()> {
    let refuse = |message: String| Err(Error::InvalidInput(format!("{message} {nothing}")));
    for layer in now {
        let seen = shown.iter().find(|(number, _)| *number == layer.number);
        if layer.head.is_empty() || seen.is_none_or(|(_, head)| *head != layer.head) {
            return refuse(format!(
                "The stack changed at PR #{}. Refresh it before trying again.",
                layer.number
            ));
        }
    }
    if now.len() != shown.len() {
        return refuse(CHANGED.into());
    }
    if let Some(layer) = now.iter().find(|layer| layer.state != LayerState::Open) {
        return refuse(format!("{UNSUPPORTED} PR #{} is not open.", layer.number));
    }
    Ok(())
}

/// The stack number `stack` of the pull request `number`, read again.
fn still_there(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    stack: u64,
    nothing: &str,
) -> Result<PrStack> {
    pr_stack(dir, repo, number)?
        .filter(|now| now.number == stack && now.position(number).is_some())
        .ok_or_else(|| Error::InvalidInput(format!("{CHANGED} {nothing}")))
}

/// How GitHub took a stack merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackMerge {
    Merged,
    Queued,
}

/// Merges `number` and every open layer below it in one request, only while they are still the
/// `shown` heads. GitHub checks each layer's rules, so all of them merge or none does.
///
/// Blocking, for up to five minutes.
///
/// # Errors
/// [`Error::InvalidInput`] when nothing was merged, [`Error::Unsure`] when it may have been.
pub fn merge_stack(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    stack: u64,
    method: MergeMethod,
    shown: &[(u64, String)],
) -> Result<StackMerge> {
    const NOTHING: &str = "Nothing was merged.";
    let method = match method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
        MergeMethod::FastForward => {
            return Err(Error::InvalidInput(
                "GitHub has no fast-forward merge".into(),
            ));
        }
    };
    let dir = absolute(dir)?;
    let now = still_there(&dir, repo, number, stack, NOTHING)?;
    let layers = now.merge_layers(number);
    same_heads(&layers, shown, NOTHING)?;
    let Some(top) = layers.last().filter(|top| top.number == number) else {
        return Err(Error::InvalidInput(format!("{UNSUPPORTED} {NOTHING}")));
    };
    if let Some(layer) = layers.iter().find(|layer| layer.draft) {
        return Err(Error::InvalidInput(format!(
            "PR #{} is a draft. Every layer being merged must be open and ready for review. \
             {NOTHING}",
            layer.number
        )));
    }
    let path = format!("repos/{}/pulls/{number}/merge-async", repo.path);
    let body = json!({ "merge_method": method, "merge_action": "default", "sha": top.head });
    let sent =
        run_call(&dir, &CliCall::api(repo, "PUT", &path, Some(body))).map_err(
            |error| match error {
                Error::InvalidInput(said) => Error::InvalidInput(format!("{said} {NOTHING}")),
                error => error,
            },
        )?;
    let unsure = || Error::Unsure(UNREADABLE.into());
    let mut answer = parse_json(&sent.stdout).map_err(|_| unsure())?;
    let until = Instant::now() + MERGE_WAIT;
    let mut wait = Duration::from_secs(1);
    loop {
        match opt_str(&answer, "status").as_str() {
            "merged" => return Ok(StackMerge::Merged),
            "enqueued" => return Ok(StackMerge::Queued),
            "failed" => return Err(Error::InvalidInput(MERGE_REFUSED.into())),
            "pending" => {}
            _ => return Err(unsure()),
        }
        let uuid = answer
            .pointer("/details/uuid")
            .and_then(Value::as_str)
            .filter(|id| {
                !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            })
            .ok_or_else(unsure)?
            .to_owned();
        if Instant::now() >= until {
            return Err(Error::Unsure(STILL_MERGING.into()));
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_secs(10));
        answer = read_cli(
            &dir,
            "gh",
            &["api", "--hostname", &repo.domain, &format!("{path}/{uuid}")],
            number,
        )
        .and_then(|text| parse_json(&text))
        .map_err(|_| Error::Unsure(STILL_MERGING.into()))?;
    }
}

/// Refuses a rebase that would force a branch GitHub or Tempa protects, or one this account
/// cannot push to.
fn may_rewrite(dir: &Path, repo: &RepoId, base: &str, layers: &[&StackLayer]) -> Result<()> {
    let fields: String = layers
        .iter()
        .map(|layer| {
            format!(
                "p{n}:pullRequest(number:{n}){{isCrossRepository headRefName \
                 headRef{{refUpdateRule{{pattern}}}}}} ",
                n = layer.number
            )
        })
        .collect();
    let first = layers.first().map_or(0, |layer| layer.number);
    let repository = graphql(
        dir,
        repo,
        first,
        &format!("viewerPermission defaultBranchRef{{name}} {fields}"),
    )?;
    let permission = opt_str(&repository, "viewerPermission");
    if !["ADMIN", "MAINTAIN", "WRITE"].contains(&permission.as_str()) {
        return Err(Error::InvalidInput(NO_ACCESS.into()));
    }
    let default = repository
        .pointer("/defaultBranchRef/name")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Parse(UNREADABLE.into()))?;
    for layer in layers {
        let pr = &repository[format!("p{}", layer.number)];
        if pr.get("isCrossRepository") != Some(&Value::Bool(false)) {
            return Err(Error::InvalidInput(NO_ACCESS.into()));
        }
        let branch = layer.branch.as_str();
        let head = pr.get("headRef").filter(|head| !head.is_null());
        let (Some(head), true) = (head, opt_str(pr, "headRefName") == branch) else {
            return Err(Error::InvalidInput(format!(
                "{CHANGED} Nothing was rebased."
            )));
        };
        if is_protected_branch(branch)
            || [base, default, "develop"].contains(&branch)
            || !head["refUpdateRule"].is_null()
        {
            return Err(Error::InvalidInput(format!(
                "The branch {branch} of PR #{} is protected, so it is not rewritten. Nothing \
                 was rebased.",
                layer.number
            )));
        }
    }
    Ok(())
}

/// Rebases every unmerged layer of the stack on the remote, bottom to top, each onto the one
/// rebased below it, and pushes once all of them rebased. It works in a repository of its own,
/// so the checkout is not touched.
///
/// Blocking.
///
/// # Errors
/// [`Error::InvalidInput`], naming how many layers were already rewritten: those stay.
pub fn rebase_stack(dir: &Path, repo: &RepoId, stack: u64, shown: &[(u64, String)]) -> Result<()> {
    const NOTHING: &str = "Nothing was rebased.";
    let dir = absolute(dir)?;
    let top = shown.last().map_or(0, |(number, _)| *number);
    let now = still_there(&dir, repo, top, stack, NOTHING)?;
    let layers = now.unmerged();
    same_heads(&layers, shown, NOTHING)?;
    if now.layers.last().is_none_or(|last| last.number != top) || layers.is_empty() {
        return Err(Error::InvalidInput(format!("{CHANGED} {NOTHING}")));
    }
    may_rewrite(&dir, repo, &now.base, &layers)?;
    // The merged layer directly below the first open one, whose commits are left out of it.
    let merged = now
        .layers
        .iter()
        .take_while(|layer| layer.state == LayerState::Merged)
        .last()
        .map(|layer| layer.head.clone())
        .filter(|head| !head.is_empty());
    let remote = format!("https://{}/{}.git", repo.domain, repo.path);
    cascade(&remote, &now.base, &layers, merged.as_deref())
}

/// The commits `head` still has from before the layer below, now at `below`, was rebased on its
/// own: where both start with the same changes in the same order. A change that is anywhere else
/// was picked on purpose. `None` when the layer below has undone one of them since, as the
/// commit could then be either.
fn old_copies<'a>(
    git: &impl Fn(&[&str]) -> Git<'a>,
    below: &str,
    head: &str,
    base: &str,
) -> Result<Option<Vec<String>>> {
    // Commits only `with` has, oldest first, each with what it changes but not where.
    let changes = |with: &str, without: &str, reverse: bool| -> Result<Vec<(String, String)>> {
        let without = [format!("^{without}"), format!("^{base}")];
        let mut args = vec!["log", "--reverse", "--topo-order", "--no-merges"];
        args.extend(["--format=%x00%H", "--patch", "--binary", "--no-prefix"]);
        args.extend(["--no-renames", "--no-color", "--no-ext-diff"]);
        args.push("--no-textconv");
        args.extend(reverse.then_some("-R"));
        args.extend([with, &without[0], &without[1], "--"]);
        let log = git(&args).run()?;
        let log = String::from_utf8_lossy(&log.stdout);
        let commits = log.split('\0').skip(1).filter_map(|commit| {
            let (sha, patch) = commit.split_once('\n')?;
            let patch: Vec<&str> = patch
                .trim()
                .lines()
                .filter(|line| !line.starts_with("index ") && !line.starts_with("@@ "))
                .collect();
            (!patch.is_empty()).then(|| (sha.to_owned(), patch.join("\n")))
        });
        Ok(commits.collect())
    };
    // The usual case needs no patches.
    let marked = git(&["cherry", below, head, base]).run()?.text();
    if !marked.starts_with('-') {
        return Ok(Some(Vec::new()));
    }
    let theirs = changes(below, head, false)?;
    let copies: Vec<(String, String)> = changes(head, below, false)?
        .into_iter()
        .zip(&theirs)
        .take_while(|(own, theirs)| own.1 == theirs.1)
        .map(|(own, _)| own)
        .collect();
    let undone = changes(below, head, true)?
        .into_iter()
        .skip(copies.len())
        .any(|(_, undo)| copies.iter().any(|(_, patch)| *patch == undo));
    Ok((!undone).then(|| copies.into_iter().map(|(sha, _)| sha).collect()))
}

/// The work of [`rebase_stack`] against `remote`. Git asks `gh` for the credential, so no
/// token is on a command line, in a file or in the temporary repository.
fn cascade(remote: &str, base: &str, layers: &[&StackLayer], merged: Option<&str>) -> Result<()> {
    let scratch = tempfile::Builder::new()
        .prefix("tempa-stack-rebase-")
        .tempdir()
        .map_err(Error::Io)?;
    let dir = scratch.path();
    let git = |args: &[&str]| {
        Git::new(dir, args.iter().copied())
            .config("core.hooksPath=/dev/null")
            .config("commit.gpgsign=false")
            .config("push.gpgSign=false")
            .config("rebase.updateRefs=false")
            // The commits are rewritten by Tempa, whose identity no signing key is for.
            .config("user.name=Tempa")
            .config("user.email=tempa@localhost")
            .config("credential.helper=")
            .config("credential.helper=!gh auth git-credential")
            .timeout(LONG_TIMEOUT)
    };
    let stopped = |step: &str, number: u64, done: usize, error: Error| {
        // Git repeats what the host printed.
        let error = shown(&error.to_string().replace('\n', " "));
        let done = match done {
            0 => "Nothing was rebased.".to_owned(),
            1 => "1 layer was rebased.".to_owned(),
            done => format!("{done} layers were rebased."),
        };
        Error::InvalidInput(format!(
            "Stack rebase stopped at PR #{number} while {step}. {done} {error}"
        ))
    };
    let first = layers.first().map_or(0, |layer| layer.number);
    for branch in layers
        .iter()
        .map(|layer| layer.branch.as_str())
        .chain([base])
    {
        git(&["check-ref-format", &format!("refs/heads/{branch}")])
            .run()
            .map_err(|error| stopped("preparing", first, 0, error))?;
    }
    let mut fetch: Vec<String> = ["fetch", "--quiet", "--no-tags", "origin"]
        .map(String::from)
        .into();
    fetch.extend(
        std::iter::once(base)
            .chain(layers.iter().map(|layer| layer.branch.as_str()))
            .map(|branch| format!("+refs/heads/{branch}:refs/remotes/origin/{branch}")),
    );
    git(&["init", "--quiet"])
        .run()
        .and_then(|_| git(&["remote", "add", "origin", remote]).run())
        .map_err(|error| stopped("preparing", first, 0, error))?;
    let fetch: Vec<&str> = fetch.iter().map(String::as_str).collect();
    git(&fetch)
        .timeout(NETWORK_TIMEOUT)
        .run()
        .map_err(|error| stopped("fetching", first, 0, error))?;

    // Every branch is compared before any of them is written.
    for layer in layers {
        let fetched = git(&[
            "rev-parse",
            &format!("refs/remotes/origin/{}", layer.branch),
        ])
        .run()
        .map_err(|error| stopped("fetching", layer.number, 0, error))?;
        if fetched.text() != layer.head {
            return Err(Error::InvalidInput(format!(
                "The stack changed at PR #{}. Refresh it before trying again. Nothing was rebased.",
                layer.number
            )));
        }
    }

    // All layers rebase before the first push, so a conflict higher up rewrites nothing.
    let base = format!("origin/{base}");
    let mut parent_old = base.clone();
    let mut parent_new = base.clone();
    let mut pushes = Vec::new();
    for (index, layer) in layers.iter().enumerate() {
        let number = layer.number;
        let fail = |step: &'static str| move |error| stopped(step, number, 0, error);
        // Left out of this layer: the merged layer or the fork point below the bottom one,
        // the head shown for the layer below above it. A squash merge leaves the merged
        // layer's commits outside the base's history.
        let upstream = if index > 0 {
            parent_old.clone()
        } else {
            let ancestor = merged.filter(|sha| {
                git(&["merge-base", "--is-ancestor", sha, &layer.head])
                    .run()
                    .is_ok()
            });
            match ancestor {
                Some(sha) => sha.to_owned(),
                None => git(&["merge-base", &parent_old, &layer.head])
                    .run()
                    .map_err(fail("reading the fork point"))?
                    .text(),
            }
        };
        // What the base already has is left out too, such as a commit merged into this layer
        // and reverted on the base since. Rebase takes one upstream, so this joins them.
        let mut known = vec![upstream.clone(), base.clone()];
        if index > 0 {
            let copies = old_copies(&git, &upstream, &layer.head, &base)
                .map_err(fail("reading the layer below"))?
                .ok_or_else(|| {
                    Error::InvalidInput(format!(
                        "PR #{number} starts with a commit that the layer below it has undone. \
                         Nothing was rebased; resolve #{number} with `gh stack rebase` and push."
                    ))
                })?;
            known.extend(copies);
        }
        let tree = format!("{upstream}^{{tree}}");
        let mut join = vec!["commit-tree", &tree, "-m", "left out"];
        join.extend(known.iter().flat_map(|commit| ["-p", commit.as_str()]));
        let left_out = git(&join).run().map_err(fail("reading the base"))?.text();
        git(&["checkout", "--quiet", "--detach", &layer.head])
            .run()
            .map_err(fail("checking out"))?;
        // Without `--reapply-cherry-picks` a commit is skipped in silence when the base ever had
        // the same patch, also when the base has reverted it since. One the base still has turns
        // empty and is dropped either way.
        let rebase = git(&[
            "rebase",
            "--quiet",
            "--reapply-cherry-picks",
            "--onto",
            &parent_new,
            &left_out,
        ]);
        if let Err(error) = rebase.run() {
            let conflicted = git(&["ls-files", "--unmerged"])
                .run()
                .is_ok_and(|found| !found.text().is_empty());
            return Err(if conflicted {
                let below = if index > 0 {
                    "the layer below it"
                } else {
                    base.strip_prefix("origin/").unwrap_or(&base)
                };
                Error::InvalidInput(format!(
                    "PR #{number} conflicts with {below}. Nothing was rebased; \
                     resolve #{number} with `gh stack rebase` and push."
                ))
            } else {
                stopped("rebasing", number, 0, error)
            });
        }
        let rebased = git(&["rev-parse", "HEAD"])
            .run()
            .map_err(fail("rebasing"))?
            .text();
        let below = git(&["rev-parse", &parent_new])
            .run()
            .map_err(fail("rebasing"))?
            .text();
        if rebased == below {
            return Err(Error::InvalidInput(format!(
                "PR #{number} would be left with no commits, and GitHub would close it. Nothing \
                 was rebased."
            )));
        }
        if rebased != layer.head {
            pushes.push((*layer, rebased.clone()));
        }
        parent_old = layer.head.clone();
        parent_new = rebased;
    }

    for (done, (layer, rebased)) in pushes.iter().enumerate() {
        let lease = format!(
            "--force-with-lease=refs/heads/{}:{}",
            layer.branch, layer.head
        );
        let to = format!("{rebased}:refs/heads/{}", layer.branch);
        git(&["push", "--quiet", &lease, "origin", &to])
            .timeout(NETWORK_TIMEOUT)
            .run()
            .map_err(|error| stopped("pushing", layer.number, done, error))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

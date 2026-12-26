//! Workflow runs of a pull request that wait for a maintainer, as GitHub holds those of a fork
//! back. Approving one runs the pull request's code, so it only goes ahead for the head commit
//! the reader saw, and only for runs that can be told to be this pull request's.

use std::path::Path;

use serde_json::Value;

use crate::gh_auth::acting_on;
use crate::pr::{opt_str, parse_json};
use crate::pr_actions::{CliCall, check_sha, encode, run_call};
use crate::pr_detail::{RepoId, read_cli};
use crate::{Error, Result};

/// Pages of 100 waiting runs read; more than that is refused.
const PAGES: usize = 10;

/// What the host holds of the head right now.
struct Head {
    sha: String,
    branch: String,
    owner: String,
    cross: bool,
    open: bool,
}

fn head(dir: &Path, repo: &RepoId, number: u64) -> Result<Head> {
    let n = number.to_string();
    let slug = format!("{}/{}", repo.domain, repo.path);
    let answer = parse_json(&read_cli(
        dir,
        "gh",
        &[
            "pr",
            "view",
            &n,
            "-R",
            &slug,
            "--json",
            "state,headRefOid,headRefName,headRepositoryOwner,isCrossRepository",
        ],
        number,
    )?)?;
    let head = Head {
        sha: opt_str(&answer, "headRefOid"),
        branch: opt_str(&answer, "headRefName"),
        owner: answer["headRepositoryOwner"]["login"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        cross: answer["isCrossRepository"] == true,
        open: opt_str(&answer, "state") == "OPEN",
    };
    if head.sha.is_empty() || head.branch.is_empty() || head.owner.is_empty() {
        return Err(refused("GitHub did not report the whole head of", number));
    }
    Ok(head)
}

fn refused(why: &str, number: u64) -> Error {
    Error::InvalidInput(format!("{why} #{number}"))
}

fn get(dir: &Path, repo: &RepoId, number: u64, path: &str) -> Result<Value> {
    parse_json(&read_cli(
        dir,
        "gh",
        &["api", "--hostname", &repo.domain, path],
        number,
    )?)
}

/// The ids of the runs among `runs` that are pull request `number`'s. GitHub names no pull
/// request on a fork's run; a run of the same repository without one cannot be placed.
fn own_runs(runs: &[Value], number: u64, cross: bool) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    for run in runs {
        let of = run["pull_requests"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        if of.is_empty() && !cross {
            return Err(refused(
                "GitHub did not say which pull request a run belongs to, on",
                number,
            ));
        }
        if of.is_empty() || of.iter().any(|pr| pr["number"] == number) {
            ids.extend(run["id"].as_u64());
        }
    }
    Ok(ids)
}

/// Whether `pulls` holds only `number` with this head commit: a fork's run names no pull
/// request, so the head has to.
fn only_head(pulls: &Value, number: u64, sha: &str) -> bool {
    let mut with_head = pulls
        .as_array()
        .into_iter()
        .flatten()
        .filter(|pr| pr["head"]["sha"] == sha);
    with_head.next().is_some_and(|pr| pr["number"] == number) && with_head.next().is_none()
}

fn waiting_of(dir: &Path, repo: &RepoId, number: u64, head: &Head) -> Result<Vec<u64>> {
    let mut runs = Vec::new();
    for page in 1..=PAGES {
        let path = format!(
            "repos/{}/actions/runs?head_sha={}&branch={}&event=pull_request\
             &status=action_required&per_page=100&page={page}",
            repo.path,
            encode(&head.sha),
            encode(&head.branch),
        );
        let answer = get(dir, repo, number, &path)?;
        let batch = answer["workflow_runs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let full = batch.len() >= 100;
        runs.extend(batch);
        if !full {
            break;
        }
        if page == PAGES {
            return Err(refused("too many workflow runs wait on", number));
        }
    }
    let ids = own_runs(&runs, number, head.cross)?;
    if ids.is_empty() {
        return Ok(ids);
    }
    let path = format!(
        "repos/{}/pulls?state=open&head={}&per_page=100",
        repo.path,
        encode(&format!("{}:{}", head.owner, head.branch)),
    );
    if !only_head(&get(dir, repo, number, &path)?, number, &head.sha) {
        return Err(refused(
            "another open pull request has the same head, so its runs cannot be told from those of",
            number,
        ));
    }
    Ok(ids)
}

/// How many workflow runs of pull request `number` wait for approval.
pub(crate) fn waiting(dir: &Path, repo: &RepoId, number: u64) -> Result<u32> {
    let _of = acting_on(repo);
    let head = head(dir, repo, number)?;
    let runs = waiting_of(dir, repo, number, &head)?;
    Ok(u32::try_from(runs.len()).unwrap_or(u32::MAX))
}

/// Approves every waiting run of `number`, only while its head is still `seen`. The head and
/// the runs that wait are read again before each approval.
pub(crate) fn approve(dir: &Path, repo: &RepoId, number: u64, seen: &str) -> Result<()> {
    check_sha(seen)?;
    let _of = acting_on(repo);
    let moved = || {
        refused(
            "new commits arrived before the workflows could be approved on",
            number,
        )
    };
    let first = head(dir, repo, number)?;
    if first.sha != seen || !first.open {
        return Err(moved());
    }
    let runs = waiting_of(dir, repo, number, &first)?;
    if runs.is_empty() {
        return Err(refused("no workflow run waits for approval on", number));
    }
    for run in runs {
        let now = head(dir, repo, number)?;
        let same = now.branch == first.branch && now.owner == first.owner;
        if now.sha != seen || !now.open || !same {
            return Err(moved());
        }
        // Someone else may have approved it meanwhile.
        if !waiting_of(dir, repo, number, &now)?.contains(&run) {
            continue;
        }
        let path = format!("repos/{}/actions/runs/{run}/approve", repo.path);
        let mut call = CliCall::new(
            "gh",
            &["api", "--hostname", &repo.domain, "--method", "POST", &path],
        );
        call.of = Some(repo.clone());
        run_call(dir, &call)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_runs_that_are_surely_this_pull_requests_are_approved() {
        let runs = [
            json!({"id": 1, "pull_requests": [{"number": 5}]}),
            json!({"id": 2, "pull_requests": [{"number": 6}]}),
            json!({"id": 3, "pull_requests": []}),
        ];
        assert_eq!(own_runs(&runs, 5, true).unwrap(), [1, 3]);
        assert!(own_runs(&runs, 5, false).is_err());
        let pull = |number: u64, sha: &str| json!({"number": number, "head": {"sha": sha}});
        assert!(only_head(&json!([pull(5, "a"), pull(6, "b")]), 5, "a"));
        assert!(!only_head(&json!([pull(5, "a"), pull(6, "a")]), 5, "a"));
        assert!(!only_head(&json!([pull(6, "a")]), 5, "a"));
    }
}

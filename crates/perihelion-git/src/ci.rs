//! CI of the current branch's pull request: one combined verdict over its checks, and the
//! failing GitHub Actions logs, trimmed so they fit in an agent prompt (GitHub only).

use std::collections::HashSet;
use std::path::Path;

use crate::git::{NETWORK_TIMEOUT, absolute};
use crate::pr::{
    PrCheck, PrHost, PullRequestInfo, cli_failed, detect_pr_host, github_pr_from_value, parse_json,
    pr_checks, run_cli, run_cli_tail, str_field,
};
use crate::pr_detail::RepoId;
use crate::{Error, Result};

/// The pull request of the current branch with its head commit and CI checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiStatus {
    /// The pull request.
    pub pr: PullRequestInfo,
    /// Full SHA of the PR's head commit, so a new push reads as a new CI round.
    pub head_sha: String,
    /// Its checks, as `gh pr checks` reports them.
    pub checks: Vec<PrCheck>,
    /// GitHub's `mergeable`: `MERGEABLE`, `CONFLICTING` or `UNKNOWN` (still being worked out).
    pub mergeable: String,
    /// GitHub's `reviewDecision`: `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED`, or empty
    /// when the repository asks for no review.
    pub review_decision: String,
}

/// What the checks of a pull request add up to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CiVerdict {
    /// No checks reported.
    NoChecks,
    /// At least one check has not finished yet.
    Pending,
    /// Every finished check passed (skipped and cancelled ones aside).
    Passing,
    /// Every check finished and these failed.
    Failing(Vec<PrCheck>),
}

/// Whether a raw `gh` check state means the check failed.
pub fn check_failed(state: &str) -> bool {
    matches!(
        state.to_ascii_uppercase().as_str(),
        "FAILURE" | "ERROR" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED" | "FAIL"
    )
}

/// Whether a raw `gh` check state means the check has not finished.
pub fn check_pending(state: &str) -> bool {
    matches!(
        state.to_ascii_uppercase().as_str(),
        "PENDING" | "IN_PROGRESS" | "QUEUED" | "WAITING" | "EXPECTED" | "REQUESTED"
    )
}

/// Combines `checks` into one verdict. Failures only count once nothing is running, so a fix
/// is never asked for while other jobs of the same round may still fail.
pub fn ci_verdict(checks: &[PrCheck]) -> CiVerdict {
    if checks.is_empty() {
        return CiVerdict::NoChecks;
    }
    if checks.iter().any(|c| check_pending(&c.state)) {
        return CiVerdict::Pending;
    }
    let failed: Vec<PrCheck> = checks
        .iter()
        .filter(|c| check_failed(&c.state))
        .cloned()
        .collect();
    if failed.is_empty() {
        CiVerdict::Passing
    } else {
        CiVerdict::Failing(failed)
    }
}

/// The PR of the current branch with its head SHA and checks (GitHub only).
///
/// `Ok(None)` when the host is not GitHub, `gh` is not installed or the branch has no PR.
pub fn ci_status(dir: &Path) -> Result<Option<CiStatus>> {
    let dir = absolute(dir)?;
    if detect_pr_host(&dir) != PrHost::GitHub {
        return Ok(None);
    }
    let args: Vec<String> = [
        "pr",
        "view",
        "--json",
        "number,title,url,state,isDraft,headRefName,baseRefName,headRefOid,mergeable,reviewDecision",
    ]
    .iter()
    .map(|a| a.to_string())
    .collect();
    let Some(out) = run_cli(&dir, "gh", &args)? else {
        return Ok(None);
    };
    if out.code != Some(0) {
        if out
            .stderr
            .to_ascii_lowercase()
            .contains("no pull requests found")
        {
            return Ok(None);
        }
        return Err(cli_failed("gh", "pr view", &out));
    }
    let (pr, head_sha) = parse_github_pr_with_head(&out.stdout)?;
    let (mergeable, review_decision) = parse_merge_facts(&out.stdout)?;
    let checks = pr_checks(&dir)?;
    Ok(Some(CiStatus {
        pr,
        head_sha,
        checks,
        mergeable,
        review_decision,
    }))
}

/// `mergeable` and `reviewDecision` of `gh pr view --json ...` output, upper-cased; a missing
/// or `null` field reads as empty.
pub fn parse_merge_facts(json: &str) -> Result<(String, String)> {
    let value = parse_json(json)?;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase()
    };
    Ok((text("mergeable"), text("reviewDecision")))
}

/// Parses `gh pr view --json ...,headRefOid` into the PR and its head SHA.
pub fn parse_github_pr_with_head(json: &str) -> Result<(PullRequestInfo, String)> {
    let value = parse_json(json)?;
    let pr = github_pr_from_value(&value)?;
    let head = str_field(&value, "headRefOid")?;
    Ok((pr, head))
}

/// Run and job ids of a GitHub Actions details URL such as
/// `https://github.com/o/r/actions/runs/123/job/456` (the job is optional).
pub fn actions_ids(link: &str) -> Option<(u64, Option<u64>)> {
    let (_, rest) = link.split_once("/actions/runs/")?;
    let mut parts = rest.split(['/', '?', '#']);
    let run: u64 = parts.next()?.parse().ok()?;
    let job = match parts.next() {
        Some("job" | "jobs") => parts.next().and_then(|j| j.parse().ok()),
        _ => None,
    };
    Some((run, job))
}

/// Drops the `job<TAB>step<TAB>timestamp ` prefix `gh run view --log-failed` puts on each line.
fn clean_log_line(line: &str) -> &str {
    let mut rest = line;
    let mut tabs = 0;
    while tabs < 2 {
        match rest.split_once('\t') {
            Some((_, after)) => {
                rest = after;
                tabs += 1;
            }
            None => break,
        }
    }
    if tabs < 2 {
        rest = line;
    }
    // `2026-12-15T10:00:00.1234567Z message`
    match rest.split_once(' ') {
        Some((stamp, message))
            if stamp.len() >= 20 && stamp.ends_with('Z') && stamp.as_bytes()[4] == b'-' =>
        {
            message
        }
        _ => rest,
    }
}

/// The last `max_chars` characters of `text`, cut at a line start, with the ANSI colour
/// codes and `gh` line prefixes removed.
pub fn tail_log(text: &str, max_chars: usize) -> String {
    let cleaned: Vec<String> = text
        .lines()
        .map(|l| strip_ansi(clean_log_line(l)))
        .collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0;
    for line in cleaned.iter().rev() {
        let cost = line.chars().count() + 1;
        if used + cost > max_chars {
            break;
        }
        used += cost;
        kept.push(line);
    }
    kept.reverse();
    let mut out = kept.join("\n");
    if kept.len() < cleaned.len() {
        out.insert_str(0, "[… earlier lines cut]\n");
    }
    out
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The failing logs of `failed` (GitHub Actions only) of `repo`, or the folder's repository, each tail trimmed so the whole text
/// stays near `max_chars`. Checks without an Actions link, or whose log can't be read, get a
/// one-line note instead; this never fails.
pub fn failed_check_logs(
    dir: &Path,
    repo: Option<&RepoId>,
    failed: &[PrCheck],
    max_chars: usize,
) -> String {
    let Ok(dir) = absolute(dir) else {
        return String::new();
    };
    let per_check = (max_chars / failed.len().max(1)).max(500);
    let driven = repo.and_then(|repo| crate::forge::forge_for(repo).map(|forge| (forge, repo)));
    let mut seen_runs: HashSet<u64> = HashSet::new();
    let mut sections = Vec::new();
    for check in failed {
        if let Some((forge, repo)) = driven {
            let link = check.link.as_deref().unwrap_or_default();
            let text = match forge.check_log(&dir, repo, link) {
                Ok(Some(log)) if !log.trim().is_empty() => tail_log(&log, per_check),
                Ok(Some(_)) => "(the log is empty)".to_string(),
                Ok(None) if link.is_empty() => "(no log available)".to_string(),
                Ok(None) => format!("({} holds no log; details at {link})", repo.host.name()),
                Err(error) => format!("(couldn't read the log: {error})"),
            };
            sections.push(format!("=== {} ({}) ===\n{text}", check.name, check.state));
            continue;
        }
        let ids = check
            .link
            .as_deref()
            .filter(|_| repo.is_none_or(|repo| repo.host == PrHost::GitHub))
            .and_then(actions_ids);
        let text = match ids {
            Some((run, job)) => {
                if job.is_none() && !seen_runs.insert(run) {
                    continue;
                }
                match read_failed_log(&dir, repo, run, job) {
                    Ok(log) if !log.trim().is_empty() => tail_log(&log, per_check),
                    Ok(_) => "(the failed log is empty)".to_string(),
                    Err(error) => format!("(couldn't read the log: {error})"),
                }
            }
            None => match &check.link {
                Some(link) => format!("(not a GitHub Actions job; details at {link})"),
                None => "(no log available)".to_string(),
            },
        };
        sections.push(format!("=== {} ({}) ===\n{text}", check.name, check.state));
    }
    sections.join("\n\n")
}

fn read_failed_log(
    dir: &Path,
    repo: Option<&RepoId>,
    run: u64,
    job: Option<u64>,
) -> Result<String> {
    let mut args = vec!["run".to_string(), "view".to_string()];
    match job {
        Some(job) => args.extend(["--job".to_string(), job.to_string()]),
        None => args.push(run.to_string()),
    }
    args.push("--log-failed".to_string());
    if let Some(repo) = repo {
        args.extend(["-R".to_string(), repo.slug()]);
    }
    let out = run_cli_tail(dir, "gh", &args, NETWORK_TIMEOUT)?
        .ok_or_else(|| Error::InvalidInput("`gh` CLI not found on PATH".to_string()))?;
    if out.code != Some(0) {
        return Err(cli_failed("gh", "run view", &out));
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, state: &str) -> PrCheck {
        PrCheck {
            name: name.into(),
            state: state.into(),
            link: None,
        }
    }

    #[test]
    fn verdicts() {
        assert_eq!(ci_verdict(&[]), CiVerdict::NoChecks);
        assert_eq!(
            ci_verdict(&[check("a", "SUCCESS"), check("b", "SKIPPED")]),
            CiVerdict::Passing
        );
        assert_eq!(
            ci_verdict(&[check("a", "FAILURE"), check("b", "IN_PROGRESS")]),
            CiVerdict::Pending
        );
        assert_eq!(
            ci_verdict(&[
                check("a", "FAILURE"),
                check("b", "SUCCESS"),
                check("c", "cancelled")
            ]),
            CiVerdict::Failing(vec![check("a", "FAILURE")])
        );
        assert!(check_failed("timed_out"));
        assert!(!check_failed("CANCELLED"));
    }

    #[test]
    fn actions_links() {
        assert_eq!(
            actions_ids("https://github.com/o/r/actions/runs/123/job/456"),
            Some((123, Some(456)))
        );
        assert_eq!(
            actions_ids("https://github.com/o/r/actions/runs/123?check_suite_focus=true"),
            Some((123, None))
        );
        assert_eq!(actions_ids("https://ci.example.com/build/9"), None);
        assert_eq!(
            actions_ids("https://github.com/o/r/actions/runs/x/job/1"),
            None
        );
    }

    #[test]
    fn log_tail() {
        let log = "build\tRun tests\t2026-12-15T10:00:00.1234567Z \u{1b}[31merror\u{1b}[0m: boom\n\
                   build\tRun tests\t2026-12-15T10:00:01.0000000Z test a ... FAILED\n\
                   plain line";
        assert_eq!(
            tail_log(log, 1000),
            "error: boom\ntest a ... FAILED\nplain line"
        );
        let cut = tail_log(log, 30);
        assert!(cut.starts_with("[… earlier lines cut]\n"));
        assert!(cut.ends_with("test a ... FAILED\nplain line"));
        assert!(!cut.contains("boom"));
    }

    #[test]
    fn pr_with_head() {
        let (pr, head) = parse_github_pr_with_head(
            r#"{"baseRefName":"main","headRefName":"x","headRefOid":"abc123","isDraft":false,
                "number":5,"state":"OPEN","title":"T","url":"https://github.com/o/r/pull/5"}"#,
        )
        .unwrap();
        assert_eq!((pr.number, head.as_str()), (5, "abc123"));
        assert!(parse_github_pr_with_head(r#"{"number":5}"#).is_err());
    }

    #[test]
    fn merge_facts() {
        assert_eq!(
            parse_merge_facts(r#"{"mergeable":"conflicting","reviewDecision":"APPROVED"}"#)
                .unwrap(),
            ("CONFLICTING".to_string(), "APPROVED".to_string())
        );
        assert_eq!(
            parse_merge_facts(r#"{"reviewDecision":null}"#).unwrap(),
            (String::new(), String::new())
        );
        assert!(parse_merge_facts("nope").is_err());
    }
}

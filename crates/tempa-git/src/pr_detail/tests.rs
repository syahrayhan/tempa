use super::*;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap()
}

/// `fixture` with `changes` written over its top-level fields.
fn changed(name: &str, changes: &str) -> String {
    let mut value = parse_json(&fixture(name)).unwrap();
    for (key, change) in parse_json(changes).unwrap().as_object().unwrap() {
        value[key] = change.clone();
    }
    value.to_string()
}

fn github(changes: &str) -> PrDetail {
    github_detail(&changed("gh_view.json", changes), &fixture("gh_repo.json")).unwrap()
}

fn gitlab(changes: &str, jobs: Option<&str>) -> PrDetail {
    let mr = parse_json(&changed("gl_mr.json", changes)).unwrap();
    gitlab_detail(&GitLabAnswers {
        mr: &mr,
        project: &fixture("gl_project.json"),
        user: r#"{"username":"me"}"#,
        commits: &fixture("gl_commits.json"),
        more_commits: None,
        approvals: &fixture("gl_approvals.json"),
        jobs,
        more_jobs: None,
    })
    .unwrap()
}

#[test]
fn github_open() {
    let pr = github("{}");
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(
        (pr.repository.domain.as_str(), pr.repository.path.as_str()),
        ("github.com", "o/r")
    );
    assert_eq!(pr.info.head_sha, "a".repeat(40));
    assert_eq!((pr.author.as_str(), pr.viewer.as_str()), ("ann", "me"));
    assert_eq!((pr.additions, pr.deletions, pr.changed_files), (10, 2, 3));
    assert_eq!(pr.labels[0].color.as_deref(), Some("d73a4a"));
    let reviewers: Vec<_> = pr
        .reviewers
        .iter()
        .map(|r| (r.login.as_str(), r.outcome, r.stale))
        .collect();
    assert_eq!(
        reviewers,
        [
            ("bob", Some(ReviewOutcome::ChangesRequested), true),
            ("cat", None, false),
            ("core", None, false),
        ]
    );
    assert_eq!(pr.decision, Some(ReviewDecision::ChangesRequested));
    assert_eq!(pr.mergeable, Mergeability::Mergeable);
    assert!(pr.behind_base && pr.can_write && !pr.is_private && !pr.is_fork);
    // The rerun of `build` replaces its failed first run.
    let checks: Vec<_> = pr
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.status))
        .collect();
    assert_eq!(
        checks,
        [
            ("build", CheckStatus::Success),
            ("lint", CheckStatus::Pending),
            ("ci/legacy", CheckStatus::Failure),
        ]
    );
    assert_eq!(pr.checks[0].link, "https://github.com/o/r/runs/2");
    assert_eq!(pr.commits[0].subject, "Add x");
    assert_eq!(pr.commits[0].author, "ann");
    assert_eq!(pr.merge_methods, [MergeMethod::Squash, MergeMethod::Rebase]);
    assert!(pr.can_auto_merge);
    assert_eq!(pr.auto_merge, None);
    assert_eq!(pr.merged_at, None);
}

#[test]
fn github_other_states() {
    assert_eq!(github(r#"{"isDraft":true}"#).state, PrState::Draft);
    let merged = github(r#"{"state":"MERGED","mergedAt":"2026-12-20T00:00:00Z"}"#);
    assert_eq!(merged.state, PrState::Merged);
    assert!(merged.merged_at.is_some());
    assert_eq!(github(r#"{"state":"CLOSED"}"#).state, PrState::Closed);
    assert!(github(r#"{"statusCheckRollup":[]}"#).checks.is_empty());
    assert_eq!(github(r#"{"author":{"login":""}}"#).author, "ghost");
    assert_eq!(github(r#"{"author":null}"#).author, "ghost");
    assert!(github(r#"{"isCrossRepository":true}"#).is_fork);
    assert_eq!(
        github(r#"{"autoMergeRequest":{"mergeMethod":"SQUASH"}}"#).auto_merge,
        Some(MergeMethod::Squash)
    );
    // Merging now would work, so there is nothing for auto-merge to wait for.
    assert!(!github(r#"{"mergeStateStatus":"CLEAN"}"#).can_auto_merge);
    // Not worked out yet, so it may turn out mergeable.
    assert!(!github(r#"{"mergeStateStatus":"UNKNOWN"}"#).can_auto_merge);
    assert!(github(r#"{"mergeStateStatus":"BLOCKED"}"#).can_auto_merge);
}

/// The fixtures with `event` as the event of the first `build` run.
fn github_with_first_run_on(event: &str) -> PrDetail {
    let repo = fixture("gh_repo.json").replacen(
        r#""event":"pull_request""#,
        &format!(r#""event":"{event}""#),
        1,
    );
    github_detail(&fixture("gh_view.json"), &repo).unwrap()
}

#[test]
fn a_pass_does_not_hide_the_failure_of_another_event() {
    let builds = |pr: &PrDetail| -> Vec<CheckStatus> {
        pr.checks
            .iter()
            .filter(|c| c.name == "build")
            .map(|c| c.status)
            .collect()
    };
    assert_eq!(
        builds(&github_with_first_run_on("push")),
        [CheckStatus::Failure, CheckStatus::Success]
    );
    // The same event again is a re-run.
    assert_eq!(
        builds(&github_with_first_run_on("pull_request")),
        [CheckStatus::Success]
    );
    // Without the events, nothing replaces anything.
    let mut repo = parse_json(&fixture("gh_repo.json")).unwrap();
    repo["data"]["repository"]["pullRequest"]["head"] = serde_json::json!({ "nodes": [] });
    let unknown = github_detail(&fixture("gh_view.json"), &repo.to_string()).unwrap();
    assert_eq!(builds(&unknown).len(), 2);
}

#[test]
fn a_partial_commit_list_says_so() {
    assert!(!github("{}").commits_truncated);
    let repo = fixture("gh_repo.json").replace(r#""totalCount":1,"#, r#""totalCount":101,"#);
    let pr = github_detail(&fixture("gh_view.json"), &repo).unwrap();
    assert!(pr.commits_truncated);

    let mr = parse_json(&fixture("gl_mr.json")).unwrap();
    let truncated = |second_page| {
        gitlab_detail(&GitLabAnswers {
            mr: &mr,
            project: &fixture("gl_project.json"),
            user: r#"{"username":"me"}"#,
            commits: &fixture("gl_commits.json"),
            more_commits: second_page,
            approvals: &fixture("gl_approvals.json"),
            jobs: None,
            more_jobs: None,
        })
        .unwrap()
        .commits_truncated
    };
    assert!(!truncated(None));
    assert!(!truncated(Some("[]")));
    assert!(truncated(Some(r#"[{"id":"c0"}]"#)));
}

#[test]
fn gitlab_is_not_approved_while_approvals_are_missing() {
    let mr = parse_json(&fixture("gl_mr.json")).unwrap();
    let decision = |approvals: &str| {
        gitlab_detail(&GitLabAnswers {
            mr: &mr,
            project: &fixture("gl_project.json"),
            user: r#"{"username":"me"}"#,
            commits: &fixture("gl_commits.json"),
            more_commits: None,
            approvals,
            jobs: None,
            more_jobs: None,
        })
        .unwrap()
        .decision
    };
    let by_bob = r#""approved_by":[{"user":{"username":"bob"}}]"#;
    assert_eq!(
        decision(&format!(r#"{{{by_bob},"approvals_left":1}}"#)),
        Some(ReviewDecision::ReviewRequired)
    );
    assert_eq!(
        decision(&format!(r#"{{{by_bob},"approvals_left":0}}"#)),
        Some(ReviewDecision::Approved)
    );
}

#[test]
fn gitlab_open() {
    let pr = gitlab("{}", Some(&fixture("gl_jobs.json")));
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.repository.path, "g/sub/r");
    assert_eq!(pr.info.head_sha, "b".repeat(40));
    assert_eq!((pr.author.as_str(), pr.viewer.as_str()), ("ann", "me"));
    assert_eq!((pr.changed_files, pr.additions), (1000, 0));
    assert_eq!(pr.labels[0].name, "bug");
    assert_eq!(pr.reviewers[0].outcome, Some(ReviewOutcome::Approved));
    assert_eq!(
        (pr.reviewers[1].login.as_str(), pr.reviewers[1].outcome),
        ("cat", None)
    );
    assert_eq!(pr.decision, Some(ReviewDecision::Approved));
    assert!(pr.is_private && pr.behind_base && pr.can_write && !pr.is_fork);
    assert_eq!(
        pr.checks.iter().map(|c| c.status).collect::<Vec<_>>(),
        [
            CheckStatus::Success,
            CheckStatus::Neutral,
            CheckStatus::Pending
        ]
    );
    assert_eq!(pr.commits[0].subject, "first");
    assert_eq!(
        pr.merge_methods,
        [MergeMethod::FastForward, MergeMethod::Squash]
    );
    assert!(pr.can_auto_merge);
}

#[test]
fn gitlab_other_states() {
    let jobs = fixture("gl_jobs.json");
    assert_eq!(
        gitlab(r#"{"draft":true}"#, Some(&jobs)).state,
        PrState::Draft
    );
    assert_eq!(
        gitlab(r#"{"state":"merged"}"#, Some(&jobs)).state,
        PrState::Merged
    );
    assert!(gitlab(r#"{"head_pipeline":null}"#, None).checks.is_empty());
    assert_eq!(gitlab(r#"{"author":null}"#, None).author, "ghost");
    assert!(gitlab(r#"{"source_project_id":2}"#, None).is_fork);
    assert_eq!(
        gitlab(r#"{"has_conflicts":true}"#, None).mergeable,
        Mergeability::Conflicting
    );
    // Unreadable jobs still show the pipeline, so a failure is not mistaken for no checks.
    let failed = gitlab(
        r#"{"head_pipeline":{"id":9,"project_id":1,"status":"failed","web_url":"u"}}"#,
        None,
    );
    assert_eq!(failed.checks[0].name, "Pipeline");
    assert_eq!(checks_state(&failed.checks), Some(ChecksState::Failing));
    // A failed child pipeline shows up although every job here passed.
    let child = gitlab(
        r#"{"head_pipeline":{"id":9,"project_id":1,"status":"failed","web_url":"u"}}"#,
        Some(r#"[{"name":"a","status":"success"}]"#),
    );
    assert_eq!(child.checks.len(), 2);
}

#[test]
fn check_states() {
    for (json, want) in [
        (r#"{"status":"QUEUED"}"#, CheckStatus::Pending),
        (
            r#"{"status":"COMPLETED","conclusion":"SUCCESS"}"#,
            CheckStatus::Success,
        ),
        (
            r#"{"status":"COMPLETED","conclusion":"ACTION_REQUIRED"}"#,
            CheckStatus::ActionRequired,
        ),
        (
            r#"{"status":"COMPLETED","conclusion":"TIMED_OUT"}"#,
            CheckStatus::Failure,
        ),
        (r#"{"conclusion":"CANCELLED"}"#, CheckStatus::Cancelled),
        (r#"{"conclusion":"SKIPPED"}"#, CheckStatus::Skipped),
        (r#"{"conclusion":"STALE"}"#, CheckStatus::Neutral),
        (r#"{"state":"EXPECTED"}"#, CheckStatus::Pending),
    ] {
        assert_eq!(github_check(&parse_json(json).unwrap()), want, "{json}");
    }
    for (status, want) in [
        ("running", CheckStatus::Pending),
        ("canceled", CheckStatus::Cancelled),
        ("manual", CheckStatus::Neutral),
        ("failed", CheckStatus::Failure),
    ] {
        assert_eq!(gitlab_status(status), want, "{status}");
    }
}

fn checks(statuses: &[CheckStatus]) -> Vec<DetailCheck> {
    statuses
        .iter()
        .map(|&status| DetailCheck {
            name: "c".into(),
            status,
            link: String::new(),
        })
        .collect()
}

#[test]
fn summary_wording() {
    use CheckStatus::*;
    for (statuses, want) in [
        (&[][..], "No checks reported"),
        (&[Success, Success], "All checks passed"),
        (&[Success, Skipped], "1 of 2 passing"),
        (&[Failure, Success, Cancelled], "2 of 3 failing"),
        (
            &[Pending, Pending, Pending, Failure, Success],
            "3 of 5 running · 1 failed",
        ),
        (&[ActionRequired, Success], "1 of 2 awaiting action"),
    ] {
        assert_eq!(check_summary(&checks(statuses), false), want);
    }
    assert_eq!(checks_state(&checks(&[Skipped, Neutral])), None);
    assert_eq!(
        checks_state(&checks(&[Pending, Cancelled])),
        Some(ChecksState::Failing)
    );
}

#[test]
fn primary_control_rows() {
    let mut pr = github(r#"{"mergeStateStatus":"BLOCKED"}"#);
    pr.checks = checks(&[CheckStatus::Success]);
    assert_eq!(primary_control(&pr), PrimaryControl::Merge);
    pr.checks = checks(&[CheckStatus::Pending]);
    assert_eq!(primary_control(&pr), PrimaryControl::EnableAutoMerge);
    pr.can_auto_merge = false;
    assert_eq!(primary_control(&pr), PrimaryControl::Merge);
    pr.merge_methods.clear();
    assert_eq!(primary_control(&pr), PrimaryControl::None);
    pr.auto_merge = Some(MergeMethod::Squash);
    assert_eq!(primary_control(&pr), PrimaryControl::AutoMergeArmed);
    pr.state = PrState::Draft;
    assert_eq!(primary_control(&pr), PrimaryControl::Ready);
    pr.can_write = false;
    assert_eq!(primary_control(&pr), PrimaryControl::None);
    pr.viewer = pr.author.clone();
    assert_eq!(primary_control(&pr), PrimaryControl::Ready);
    pr.mergeable = Mergeability::Conflicting;
    assert_eq!(primary_control(&pr), PrimaryControl::ResolveConflicts);
    pr.state = PrState::Closed;
    assert_eq!(primary_control(&pr), PrimaryControl::Closed);
    pr.state = PrState::Merged;
    assert_eq!(primary_control(&pr), PrimaryControl::Merged);
}

#[test]
fn repository_from_url() {
    let repo = RepoId::from_pr_url("https://git.example.com:8443/g/r/-/merge_requests/3").unwrap();
    assert_eq!(
        (repo.host, repo.domain.as_str(), repo.path.as_str()),
        (PrHost::GitLab, "git.example.com:8443", "g/r")
    );
    for url in [
        "https://github.com/o/r/issues/1",
        "https://github.com/r/pull/1",
        "https://github.com/-o/r/pull/1",
        "https://-host/o/r/pull/1",
        "https://github.com/o/../pull/1",
        "https://github.com/o/r/pull/x",
        "file:///o/r/pull/1",
    ] {
        assert_eq!(RepoId::from_pr_url(url), None, "{url}");
    }
}

#[test]
fn a_cut_check_list_is_never_all_passed() {
    use CheckStatus::*;
    let passed = checks(&[Success, Success]);
    assert_eq!(check_summary(&passed, true), "Showing the first 2 checks");
    assert_eq!(
        check_summary(&checks(&[Failure, Success]), true),
        "1 of 2 failing · showing the first 2 checks"
    );
    assert!(!github("{}").checks_truncated);
    let repo = fixture("gh_repo.json").replace(
        r#""contexts":{"nodes""#,
        r#""contexts":{"totalCount":120,"nodes""#,
    );
    let pr = github_detail(&fixture("gh_view.json"), &repo).unwrap();
    assert!(pr.checks_truncated);

    let mr = parse_json(&fixture("gl_mr.json")).unwrap();
    let truncated = |second_page| {
        gitlab_detail(&GitLabAnswers {
            mr: &mr,
            project: &fixture("gl_project.json"),
            user: r#"{"username":"me"}"#,
            commits: &fixture("gl_commits.json"),
            more_commits: None,
            approvals: &fixture("gl_approvals.json"),
            jobs: Some(&fixture("gl_jobs.json")),
            more_jobs: second_page,
        })
        .unwrap()
        .checks_truncated
    };
    assert!(!truncated(None));
    assert!(!truncated(Some("[]")));
    assert!(truncated(Some(r#"[{"name":"z","status":"success"}]"#)));
}

/// A read comes before a change: when it gets no answer, nothing was sent.
#[cfg(unix)]
#[test]
fn a_read_that_times_out_is_not_an_unsure_change() {
    let dir = tempfile::tempdir().unwrap();
    let wait = Duration::from_millis(100);
    let error = read_cli_within(dir.path(), "sleep", &["5"], 1, wait).unwrap_err();
    assert!(!error.unsure(), "{error}");
    assert!(error.to_string().contains("timed out"), "{error}");
}

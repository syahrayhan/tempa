mod common;

use perihelion_git::{
    Error, PrAction, PrHost, RepoId, checkout_pr, create_pr, current_pr, detect_pr_host,
    list_open_prs, parse_github_pr, parse_github_pr_list, parse_gitlab_mr, pr_checks, pr_comment,
    pr_detail, repo_of_remote, run_pr_change,
};

#[test]
fn detects_host_from_origin() {
    let t = repo!(committed);
    assert_eq!(detect_pr_host(&t.root), PrHost::Other);
    t.git(&["remote", "add", "origin", "https://example.com/o/r.git"]);
    for (url, want) in [
        ("git@github.com:o/r.git", PrHost::GitHub),
        ("https://gitlab.com/o/r.git", PrHost::GitLab),
        ("https://example.com/o/r.git", PrHost::Other),
        ("https://bitbucket.org/o/r.git", PrHost::Bitbucket),
        ("https://codeberg.org/o/r.git", PrHost::Forgejo),
        ("https://dev.azure.com/o/p/_git/r", PrHost::AzureDevOps),
    ] {
        t.git(&["remote", "set-url", "origin", url]);
        assert_eq!(detect_pr_host(&t.root), want, "{url}");
    }
}

#[test]
fn no_pr_without_supported_host() {
    let t = repo!(committed);
    assert_eq!(current_pr(&t.root).unwrap(), None);
    assert!(create_pr(&t.root, "t", "b", false).is_err());
    assert!(create_pr(&t.root, " ", "b", false).is_err());
}

#[test]
fn checkout_needs_supported_host() {
    let t = repo!(committed);
    assert!(
        checkout_pr(
            &t.root,
            &repo_of_remote("https://github.com/o/r").unwrap(),
            1
        )
        .is_err()
    );
    t.git(&["remote", "add", "origin", "https://bitbucket.org/o/r.git"]);
    assert!(
        checkout_pr(
            &t.root,
            &repo_of_remote("https://github.com/o/r").unwrap(),
            1
        )
        .is_err()
    );
}

#[test]
fn checks_and_list_are_empty_without_supported_host() {
    let t = repo!(committed);
    assert!(pr_checks(&t.root).unwrap().is_empty());
    assert!(list_open_prs(&t.root, 10).unwrap().is_empty());
    t.git(&["remote", "add", "origin", "https://git.example.com/o/r.git"]);
    assert!(pr_checks(&t.root).unwrap().is_empty());
    assert!(list_open_prs(&t.root, 10).unwrap().is_empty());
    // A host that is read says what it needs instead.
    t.git(&[
        "remote",
        "set-url",
        "origin",
        "https://bitbucket.org/o/r.git",
    ]);
    let why = list_open_prs(&t.root, 10).unwrap_err().to_string();
    assert!(why.contains("Bitbucket needs a token"), "{why}");
}

#[test]
fn parses_github_list() {
    let prs = parse_github_pr_list(
        r#"[{"number":1,"title":"A","url":"https://github.com/o/r/pull/1","state":"OPEN",
             "isDraft":false,"headRefName":"a","baseRefName":"main"}]"#,
    )
    .unwrap();
    assert_eq!(
        (prs.len(), prs[0].number, prs[0].host),
        (1, 1, PrHost::GitHub)
    );
}

#[test]
fn parses_github_and_gitlab_json() {
    let gh = parse_github_pr(
        r#"{"number":3,"title":"T","url":"https://github.com/o/r/pull/3","state":"MERGED",
            "isDraft":false,"headRefName":"h","baseRefName":"main","extra":1,
            "mergedAt":"2026-01-02T03:04:05Z","closedAt":"2026-01-02T03:04:06Z"}"#,
    )
    .unwrap();
    assert_eq!(
        (gh.host, gh.number, gh.state.as_str()),
        (PrHost::GitHub, 3, "MERGED")
    );
    assert!(!gh.is_draft);
    assert_eq!(gh.ended_at, "2026-01-02T03:04:05Z");

    let gl = parse_gitlab_mr(
        r#"{"iid":9,"title":"[Draft] T","state":"closed","source_branch":"s","target_branch":"main",
            "web_url":"https://gitlab.com/o/r/-/merge_requests/9",
            "merged_at":null,"closed_at":"2026-01-02T03:04:07Z"}"#,
    )
    .unwrap();
    assert_eq!(
        (gl.host, gl.number, gl.state.as_str()),
        (PrHost::GitLab, 9, "CLOSED")
    );
    assert!(gl.is_draft);
    assert_eq!(gl.ended_at, "2026-01-02T03:04:07Z");
    assert_eq!(gl.base_branch, "main");

    assert!(parse_github_pr(r#"{"number":"x"}"#).is_err());
    assert!(parse_gitlab_mr("[]").is_err());
}

#[test]
fn comment_and_merge_need_supported_host() {
    let t = repo!(committed);
    assert!(matches!(
        pr_comment(&t.root, 1, "hi"),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        pr_comment(&t.root, 1, "  "),
        Err(Error::InvalidInput(m)) if m.contains("empty")
    ));
    assert!(matches!(pr_detail(&t.root, 1), Err(Error::InvalidInput(_))));
    let repository = RepoId::from_pr_url("https://github.com/o/r/pull/1").unwrap();
    let unpinned = PrAction::Approve {
        head: String::new(),
    };
    assert!(matches!(
        run_pr_change(&t.root, &repository, 1, &unpinned),
        Err(Error::InvalidInput(_))
    ));
}

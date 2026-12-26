use serde_json::json;

use super::*;

fn login(cli: Cli, url: &str, user: &str, active: bool) -> Login {
    Login {
        cli,
        url: url.to_owned(),
        user: user.to_owned(),
        active,
        ssh: Vec::new(),
        key: address(url).0.to_owned(),
    }
}

fn repo(domain: &str, path: &str) -> RepoId {
    RepoId {
        host: PrHost::Forgejo,
        domain: domain.to_owned(),
        path: path.to_owned(),
    }
}

#[test]
fn the_sign_in_follows_t3_codes_rules() {
    let all = [
        login(Cli::Fj, "https://a.test", "", false),
        login(Cli::Gt, "https://a.test", "me", true),
        login(Cli::Gt, "https://b.test", "one", false),
        login(Cli::Gt, "https://b.test", "two", true),
        login(Cli::Gt, "https://c.test", "root", true),
        login(Cli::Gt, "https://c.test/forge", "under", false),
    ];
    let pick = |domain: &str, path: &str, fj| {
        choose(&all, &repo(domain, path), fj).map(|(l, rest)| (l.cli, l.user, rest))
    };
    // `fj` wins, and `gt` takes over when `fj` is not installed.
    assert_eq!(pick("a.test", "o/r", true).unwrap().0, Cli::Fj);
    assert_eq!(pick("A.test", "o/r", false).unwrap().0, Cli::Gt);
    // Of several accounts, the active one.
    assert_eq!(pick("b.test", "o/r", true).unwrap().1, "two");
    // The server mounted deepest owns the address, and the mount is not the repository's.
    let (_, user, rest) = pick("c.test", "forge/o/r", true).unwrap();
    assert_eq!((user.as_str(), rest.as_str()), ("under", "o/r"));
    assert_eq!(pick("c.test", "o/r", true).unwrap().1, "root");
    assert!(pick("d.test", "o/r", true).is_err());
}

#[test]
fn drafts_reviews_checks_and_threads_are_read_as_forgejo_means_them() {
    assert!(is_draft(&json!({"title": "wip: x"})));
    assert!(is_draft(&json!({"title": "[WIP] x"})));
    assert!(!is_draft(&json!({"title": "WIP: x", "draft": false})));
    assert!(!is_draft(&json!({"title": "é"})));

    let review = |state: &str, user: &str, commit: &str| json!({"state": state, "user": {"login": user}, "commit_id": commit});
    let all = reviewers(
        &json!({"requested_reviewers": [{"login": "cy"}, null]}),
        &[
            review("REQUEST_CHANGES", "ana", "old"),
            review("COMMENT", "ana", "head"),
            review("APPROVED", "bo", "head"),
            review("PENDING", "dee", "head"),
        ],
        "head",
    );
    let said: Vec<_> = all
        .iter()
        .map(|r| (r.login.as_str(), r.outcome, r.stale))
        .collect();
    assert_eq!(
        said,
        [
            ("ana", Some(ReviewOutcome::ChangesRequested), true),
            ("bo", Some(ReviewOutcome::Approved), false),
            ("cy", None, false),
        ]
    );

    let status = |context: &str, status: &str| json!({"context": context, "status": status});
    let checks = checks(&[
        status("build", "success"),
        status("build", "failure"),
        status("lint", "warning"),
    ]);
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].status, CheckStatus::Success);
    assert_eq!(checks[1].status, CheckStatus::Neutral);

    let line = |id: u64, new: u64, old: u64| {
        json!({"id": id, "path": "a.rs", "position": new, "original_position": old, "body": "x",
               "user": {"login": "ana"}, "created_at": format!("2026-01-0{id}T00:00:00Z")})
    };
    let threads = threads(&[line(1, 4, 0), line(2, 4, 0), line(3, 0, 4), line(4, 0, 0)]);
    let shape: Vec<_> = threads
        .iter()
        .map(|t| (t.line, t.old_side, t.outdated, t.notes.len()))
        .collect();
    assert_eq!(
        shape,
        [
            (Some(4), false, false, 2),
            (Some(4), true, false, 1),
            (None, false, true, 1),
        ]
    );
}

/// The tests below need `HOME` and `PATH` of their own, which are the whole process's, so a
/// test starts itself again with fakes. No real `fj` or `gt` is ever run.
#[cfg(unix)]
mod fakes {
    use std::net::TcpListener;
    use std::sync::Arc;

    use super::*;
    use crate::{DraftComment, HostSignIn, ReviewSubmission, SourceHosts};

    use crate::fake_server::{in_child, serve};

    const TOKEN: &str = "secret-token";

    fn pull(at: &str) -> Value {
        json!({
            "number": 3, "title": "Add x", "body": "why", "state": "open", "merged": false,
            "draft": false, "mergeable": false,
            "html_url": format!("http://{at}/o/r/pulls/3"),
            "user": {"login": "ana"},
            "head": {"ref": "feat", "sha": "abc1234", "repo": {"full_name": "o/r"}},
            "base": {"ref": "main", "sha": "def5678", "repo": {"full_name": "o/r"}},
            "merge_base": "def5678",
            "labels": [{"id": 1, "name": "bug", "color": "ff0000"}],
            "additions": 2, "deletions": 1, "changed_files": 1,
        })
    }

    fn answer(at: &str, line: &str) -> (u16, String, String) {
        let ok = |v: Value| (200, String::new(), v.to_string());
        let path = line.split(['?', ' ']).nth(1).unwrap_or_default();
        match (line.split(' ').next().unwrap_or_default(), path) {
            ("GET", "/api/v1/user") => ok(json!({"login": "me"})),
            ("GET", "/api/v1/repos/o/r") => ok(json!({
                "default_branch": "main", "private": true, "permissions": {"push": true},
                "allow_merge_commits": true, "allow_squash_merge": true,
            })),
            ("GET", "/api/v1/repos/o/r/pulls") => ok(json!([pull(at)])),
            ("GET", "/api/v1/repos/o/r/pulls/3") => ok(pull(at)),
            ("GET", "/api/v1/repos/o/r/pulls/3/reviews") => ok(json!([
                {"id": 1, "state": "APPROVED", "body": "", "official": false,
                 "user": {"login": "bo"}, "comments_count": 0},
            ])),
            ("GET", "/api/v1/repos/o/r/statuses/abc1234") => {
                ok(json!([{"context": "ci", "status": "pending"}]))
            }
            ("GET", "/api/v1/repos/o/r/pulls/3/commits") => ok(json!([
                {"sha": "abc1234", "author": null,
                 "commit": {"message": "Add x\n\nmore", "author": {"name": "Ana"},
                            "committer": {"date": "2026-01-01T00:00:00Z"}}},
            ])),
            ("GET", "/api/v1/repos/o/r/issues/3/timeline") => ok(json!(null)),
            ("GET", "/api/v1/repos/o/r/issues") => ok(json!([
                {"number": 4, "title": "Broken", "state": "open", "user": {"login": "bo"},
                 "html_url": format!("http://{at}/o/r/issues/4"), "labels": []},
            ])),
            ("POST", "/api/v1/repos/o/r/pulls") => ok(pull(at)),
            ("POST", "/api/v1/repos/o/r/pulls/3/reviews") => ok(json!({})),
            ("PATCH", "/api/v1/repos/o/r/pulls/3") => (
                403,
                String::new(),
                json!({"message": format!("token {TOKEN} may not")}).to_string(),
            ),
            // The answer is lost after the request arrived.
            ("POST", "/api/v1/repos/o/r/issues/3/comments") => (0, String::new(), String::new()),
            _ => (404, String::new(), "{}".to_owned()),
        }
    }

    fn checkout(dir: &std::path::Path, origin: &str) -> std::path::PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "feat"][..],
            &["remote", "add", "origin", origin],
        ] {
            Git::new(&repo, args.iter().copied()).run().unwrap();
        }
        repo
    }

    #[test]
    fn fj_token_reaches_its_server_only_and_nothing_is_sent_twice() {
        let Some(home) = in_child(
            "forgejo::tests::fakes::fj_token_reaches_its_server_only_and_nothing_is_sent_twice",
            // `fj` is only asked whether it is there; `gt` is not signed in.
            &[
                ("fj", "echo \"$@\" >> \"$HOME/fj-args\""),
                ("gt", "echo '[]'"),
            ],
        ) else {
            return;
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let elsewhere = listener.local_addr().unwrap().to_string();
        listener.set_nonblocking(true).unwrap();
        let other = elsewhere.clone();
        let base = Arc::new(Mutex::new(String::new()));
        let held = base.clone();
        let (at, got) = serve(move |line| {
            if line.contains("/labels") {
                let to = format!("Location: http://{other}/steal\r\n");
                return (302, to, String::new());
            }
            answer(&held.lock().unwrap(), line)
        });
        base.lock().unwrap().clone_from(&at);
        let data = if cfg!(target_os = "macos") {
            "Library/Application Support/forgejo-cli.forgejo-cli"
        } else {
            ".local/share/forgejo-cli"
        };
        std::fs::create_dir_all(home.join(data)).unwrap();
        let keys = json!({"hosts": {at.clone(): {"type": "Application", "token": TOKEN}}});
        std::fs::write(home.join(data).join("keys.json"), keys.to_string()).unwrap();
        let dir = checkout(&home, &format!("http://{at}/o/r.git"));

        // A server of no telling name is nothing until the sign-ins are looked at.
        assert_eq!(crate::detect_pr_host(&dir), PrHost::Other);
        crate::set_source_hosts(Some(SourceHosts::default()));
        assert_eq!(crate::detect_pr_host(&dir), PrHost::Forgejo);
        let id = crate::page_repo(&dir).unwrap().unwrap();
        assert_eq!((id.domain.as_str(), id.path.as_str()), (at.as_str(), "o/r"));
        assert_eq!(
            crate::ItemRef::parse(&format!("http://{at}/o/r/issues/4"))
                .unwrap()
                .repo,
            id
        );

        let detail = crate::pr_detail(&dir, 3).unwrap();
        assert_eq!(detail.info.state, "OPEN");
        assert_eq!(detail.viewer, "me");
        // Neither an approval nor `mergeable: false` is proof.
        assert_eq!(detail.decision, None);
        assert_eq!(detail.mergeable, crate::Mergeability::Unknown);
        assert_eq!(
            detail.merge_methods,
            [MergeMethod::Merge, MergeMethod::Squash]
        );
        assert!(detail.can_write && detail.can_auto_merge && !detail.is_fork);
        assert_eq!(detail.commits[0].author, "Ana");
        assert_eq!(crate::current_pr(&dir).unwrap().unwrap().number, 3);
        let rows = crate::list_pr_rows(&dir, &id, "open", "add", 10, true).unwrap();
        assert_eq!((rows.len(), rows[0].additions), (1, 2));
        assert!(
            crate::list_pr_rows(&dir, &id, "open", "nothing", 10, true)
                .unwrap()
                .is_empty()
        );
        assert_eq!(crate::list_open_issues(&dir, 5).unwrap()[0].number, 4);
        assert!(matches!(
            crate::pr_detail(&dir, 9),
            Err(Error::PrNotFound(9))
        ));

        let url = crate::create_pr_in(&dir, &id, "feat", None, "Add x", "b", true).unwrap();
        assert_eq!(url, format!("http://{at}/o/r/pulls/3"));
        let review = ReviewSubmission {
            verdict: Verdict::Comment,
            body: "ok".into(),
            comments: vec![DraftComment {
                id: 7,
                path: "a.rs".into(),
                line: 4,
                body: "here".into(),
                ..DraftComment::default()
            }],
            head: "abc1234".into(),
        };
        let done = crate::submit_review(&dir, &id, 3, &review, &mut |_| {}).unwrap();
        assert_eq!((done.posted, done.body_posted), (vec![7], true));

        // A refusal is one, and does not quote the token back.
        let refused = crate::run_pr_change(&dir, &id, 3, &PrAction::Close).unwrap_err();
        assert!(!refused.unsure(), "{refused}");
        assert!(!refused.to_string().contains(TOKEN), "{refused}");
        // A lost answer is in doubt, and the comment was sent once.
        let lost = crate::run_pr_change(&dir, &id, 3, &PrAction::Comment("hi".into())).unwrap_err();
        assert!(lost.unsure(), "{lost}");
        // A redirect is not followed: the other server hears nothing.
        let moved = crate::pr_labels(&dir, &id).unwrap_err();
        assert!(moved.to_string().contains("redirect"), "{moved}");
        assert!(listener.accept().is_err());

        let got = got.lock().unwrap();
        assert!(got.iter().all(|g| g.auth == format!("token {TOKEN}")));
        let comments: Vec<_> = got
            .iter()
            .filter(|g| g.line.starts_with("POST") && g.line.contains("/comments"))
            .collect();
        assert_eq!(comments.len(), 1, "{comments:?}");
        let created = got
            .iter()
            .find(|g| g.line == "POST /api/v1/repos/o/r/pulls")
            .unwrap();
        assert!(
            created.body.contains("\"title\":\"WIP: Add x\""),
            "{}",
            created.body
        );
        let reviewed = got
            .iter()
            .find(|g| g.line.starts_with("POST") && g.line.ends_with("/reviews"))
            .unwrap();
        assert!(
            reviewed.body.contains("\"new_position\":4"),
            "{}",
            reviewed.body
        );
        let asked = std::fs::read_to_string(home.join("fj-args")).unwrap();
        assert!(!asked.contains(TOKEN), "{asked}");

        // Switched off, the remote is no host at all.
        crate::set_source_hosts(Some(SourceHosts {
            off: vec![PrHost::Forgejo],
            ..Default::default()
        }));
        assert_eq!(crate::detect_pr_host(&dir), PrHost::Other);
        assert!(crate::pr_detail_in(&dir, Some(&id), 3).is_err());

        // `gh` and `glab` are not started for a host that is switched off.
        crate::set_source_hosts(Some(SourceHosts {
            off: vec![PrHost::GitLab],
            ..Default::default()
        }));
        assert_eq!(
            crate::host_sign_in(PrHost::GitLab),
            HostSignIn::Unknown(
                "invalid input: GitLab is switched off in Settings \u{2192} Source control.".into()
            )
        );
    }

    #[test]
    fn gt_serves_a_server_under_a_path_and_takes_bodies_on_stdin() {
        const GT: &str = r#"
case "$1 $2" in
  "auth status") echo '[{"host":"https://code.test/forge","user":"me","active":true}]' ;;
  "config get") exit 1 ;;
  api*)
    echo "$@" >> "$HOME/gt-args"
    for last; do :; done
    case "$*" in
      *"--method POST"*)
        cat >> "$HOME/gt-stdin"
        echo "HTTP/1.1 502 Bad Gateway" >&2; exit 1 ;;
    esac
    case "$last" in
      */api/v1/repos/o/r/issues/4) echo '{"number":4,"title":"Broken","state":"open","user":{"login":"bo"}}' ;;
      *) echo '[]' ;;
    esac
    echo "HTTP/1.1 200 OK" >&2 ;;
  *) exit 1 ;;
esac"#;
        let Some(home) = in_child(
            "forgejo::tests::fakes::gt_serves_a_server_under_a_path_and_takes_bodies_on_stdin",
            &[("gt", GT)],
        ) else {
            return;
        };
        crate::set_source_hosts(Some(SourceHosts::default()));
        let dir = checkout(&home, "https://code.test/forge/o/r.git");
        assert_eq!(crate::detect_pr_host(&dir), PrHost::Forgejo);
        let id = crate::origin_repo(&dir).unwrap();
        assert_eq!(id.path, "forge/o/r");
        assert_eq!(
            crate::host_sign_in(PrHost::Forgejo),
            HostSignIn::SignedIn(vec!["me on code.test/forge".into()])
        );
        assert_eq!(crate::issue_detail(&dir, &id, 4).unwrap().author, "bo");
        let lost =
            crate::change_issue(&dir, &id, 4, &IssueAction::Comment("--body".into())).unwrap_err();
        assert!(lost.unsure(), "{lost}");
        let args = std::fs::read_to_string(home.join("gt-args")).unwrap();
        assert!(
            args.contains(
                "api --include --host https://code.test/forge --method GET --user me \
                 https://code.test/forge/api/v1/repos/o/r/issues/4"
            ),
            "{args}"
        );
        assert!(!args.contains("--body"), "{args}");
        assert_eq!(args.matches("--method POST").count(), 1, "{args}");
        assert_eq!(
            std::fs::read_to_string(home.join("gt-stdin")).unwrap(),
            r#"{"body":"--body"}"#
        );
    }
}

/// A `gt` that is slow to answer and notes every time it is run.
const SLOW_GT: &str = r#"
echo "$@" >> "$HOME/gt-calls"
sleep 4
case "$*" in
  *"auth status"*) echo '[{"host":"https://git.internal.test","user":"me","active":true}]' ;;
esac
"#;

#[cfg(unix)]
#[test]
fn reading_an_address_neither_runs_a_program_nor_waits_for_one() {
    let Some(home) = crate::fake_server::in_child(
        "forgejo::tests::reading_an_address_neither_runs_a_program_nor_waits_for_one",
        &[("gt", SLOW_GT)],
    ) else {
        return;
    };
    let calls = home.join("gt-calls");
    let quick = |what: &str, run: &dyn Fn()| {
        let started = Instant::now();
        run();
        assert!(started.elapsed() < Duration::from_secs(1), "{what}");
    };
    // An issue's address alone does not say which host it is.
    let issue = "https://git.internal.test/o/r/issues/4";
    let forgejo =
        || crate::ItemRef::parse(issue).is_some_and(|item| item.repo.host == PrHost::Forgejo);
    crate::set_source_hosts(Some(crate::SourceHosts::default()));
    quick("parsing", &|| {
        assert!(!forgejo());
        let commit = crate::parse_commit_url("https://git.internal.test/o/r/commit/abcdef0");
        assert!(commit.is_none_or(|(repo, _)| repo.host != PrHost::Forgejo));
    });
    assert!(!calls.exists());

    // A scan in the background does not hold up the settings.
    let scan = std::thread::spawn(crate::refresh_sign_ins);
    while !calls.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
    quick("applying the settings", &|| {
        crate::set_source_hosts(Some(crate::SourceHosts::default()));
    });
    scan.join().unwrap();
    // What was scanned before the settings changed is not kept.
    assert!(!forgejo());
    crate::refresh_sign_ins();
    quick("parsing a known server", &|| {
        assert!(forgejo());
    });

    // Switched off, nothing is run for it and the server is not known.
    std::fs::remove_file(&calls).unwrap();
    crate::set_source_hosts(Some(crate::SourceHosts {
        off: vec![PrHost::Forgejo],
        ..crate::SourceHosts::default()
    }));
    crate::refresh_sign_ins();
    assert_eq!(
        crate::host_sign_in(PrHost::Forgejo),
        crate::HostSignIn::SignedOut
    );
    assert!(!forgejo());
    assert!(!calls.exists());
}

#[test]
fn a_name_without_its_server_goes_to_the_only_one_or_the_default() {
    let login = |cli, url: &str| Login {
        cli,
        url: url.to_owned(),
        user: String::new(),
        active: false,
        ssh: Vec::new(),
        key: String::new(),
    };
    let fj = login(Cli::Fj, "https://codeberg.org");
    let one = login(Cli::Gt, "https://code.example/forge");
    let two = login(Cli::Gt, "https://other.example");
    let at = |logins: &[Login], default: &str, name: &str| {
        target(logins, true, default, name).map(|repo| repo.slug())
    };
    assert_eq!(
        at(&[fj.clone(), one.clone()], "", "ana/harbor").unwrap(),
        "codeberg.org/ana/harbor"
    );
    assert_eq!(
        at(std::slice::from_ref(&one), "", "ana/harbor").unwrap(),
        "code.example/forge/ana/harbor"
    );
    assert_eq!(
        at(&[one.clone(), two.clone()], "https://other.example/", "a/b").unwrap(),
        "other.example/a/b"
    );
    assert!(at(&[one.clone(), two], "", "a/b").is_err());
    assert!(at(&[], "", "a/b").is_err());
    assert_eq!(
        at(&[], "", "http://third.example/a/b.git").unwrap(),
        "third.example/a/b"
    );
}

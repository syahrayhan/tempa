use super::*;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn repo(url: &str) -> RepoId {
    RepoId::from_pr_url(url).unwrap()
}

fn github() -> RepoId {
    repo("https://github.com/o/r/pull/5")
}

fn gitlab() -> RepoId {
    repo("https://gitlab.example.org/g/sub/r/-/merge_requests/5")
}

fn every_action(text: &str) -> Vec<PrAction> {
    let head = SHA.to_string();
    let text = || text.to_string();
    vec![
        PrAction::Merge {
            method: MergeMethod::Squash,
            head: head.clone(),
        },
        PrAction::EnableAutoMerge {
            method: MergeMethod::Merge,
            head: head.clone(),
        },
        PrAction::DisableAutoMerge,
        PrAction::Ready,
        PrAction::Draft,
        PrAction::Close,
        PrAction::Reopen,
        PrAction::Revert,
        PrAction::Approve { head },
        PrAction::Comment(text()),
        PrAction::SetTitle(text()),
        PrAction::SetBody(text()),
        PrAction::AddLabel(text()),
        PrAction::RemoveLabel(text()),
        PrAction::AskReview(text()),
        PrAction::UnaskReview(text()),
        PrAction::ResolveThread {
            id: "PRRT_abc=".to_string(),
            resolved: true,
        },
        PrAction::DeleteBranch(text()),
    ]
}

fn line(call: &CliCall) -> String {
    let mut line = format!("{} {}", call.program, call.args.join(" "));
    if let Some(stdin) = &call.stdin {
        line.push_str(" << ");
        line.push_str(stdin);
    }
    line
}

#[test]
fn every_github_action() {
    let got: Vec<String> = every_action("x")
        .iter()
        .map(|a| line(&action_command(&github(), 5, a).unwrap()))
        .collect();
    let api = "gh api --hostname github.com -X";
    let pr = |verb: &str| format!("gh pr {verb} 5 -R github.com/o/r");
    let resolve = "gh api --hostname github.com graphql -f query=mutation($id: ID!) { \
                   resolveReviewThread(input: {threadId: $id}) { thread { id } } } -f id=PRRT_abc=";
    let want = [
        format!("{} --squash --match-head-commit {SHA}", pr("merge")),
        format!("{} --auto --merge --match-head-commit {SHA}", pr("merge")),
        format!("{} --disable-auto", pr("merge")),
        pr("ready"),
        format!("{} --undo", pr("ready")),
        pr("close"),
        pr("reopen"),
        pr("revert"),
        // Built the same way as the code: key order depends on serde_json's features.
        format!(
            "{api} POST repos/o/r/pulls/5/reviews --input - << {}",
            json!({ "event": "APPROVE", "commit_id": SHA })
        ),
        format!("{} --body-file - << x", pr("comment")),
        format!("{api} PATCH repos/o/r/pulls/5 --input - << {{\"title\":\"x\"}}"),
        format!("{api} PATCH repos/o/r/pulls/5 --input - << {{\"body\":\"x\"}}"),
        format!("{api} POST repos/o/r/issues/5/labels --input - << {{\"labels\":[\"x\"]}}"),
        format!("{api} DELETE repos/o/r/issues/5/labels/x"),
        format!(
            "{api} POST repos/o/r/pulls/5/requested_reviewers --input - << \
             {{\"reviewers\":[\"x\"]}}"
        ),
        format!(
            "{api} DELETE repos/o/r/pulls/5/requested_reviewers --input - << \
             {{\"reviewers\":[\"x\"]}}"
        ),
        resolve.to_string(),
        format!("{api} DELETE repos/o/r/git/refs/heads/x"),
    ];
    assert_eq!(got, want);
}

#[test]
fn every_gitlab_action() {
    let got: Vec<String> = every_action("x")
        .iter()
        .map(|a| match action_command(&gitlab(), 5, a) {
            Ok(call) => line(&call),
            Err(_) => "refused".to_string(),
        })
        .collect();
    let url = "-R https://gitlab.example.org/g/sub/r";
    let api = "glab api --hostname gitlab.example.org -X";
    let base = "projects/g%2Fsub%2Fr/merge_requests/5";
    let json = "--input - -H Content-Type: application/json <<";
    let mr = |verb: &str| format!("glab mr {verb} 5 {url}");
    let want = [
        format!(
            "{} --yes --auto-merge=false --sha {SHA} --squash",
            mr("merge")
        ),
        format!("{} --yes --auto-merge=true --sha {SHA}", mr("merge")),
        format!("{api} POST {base}/cancel_merge_when_pipeline_succeeds"),
        format!("{} --ready", mr("update")),
        format!("{} --draft", mr("update")),
        mr("close"),
        mr("reopen"),
        "refused".to_string(),
        format!("{} --sha {SHA}", mr("approve")),
        format!("{api} POST {base}/notes {json} {{\"body\":\"x\"}}"),
        format!("{api} PUT {base} {json} {{\"title\":\"x\"}}"),
        format!("{api} PUT {base} {json} {{\"description\":\"x\"}}"),
        format!("{} --label=x", mr("update")),
        format!("{} --unlabel=x", mr("update")),
        format!("{} --reviewer=+x", mr("update")),
        format!("{} --reviewer=-x", mr("update")),
        format!("{api} PUT {base}/discussions/PRRT_abc=?resolved=true"),
        "refused".to_string(),
    ];
    assert_eq!(got, want);
}

#[test]
fn text_never_reads_as_a_flag() {
    for text in ["--admin", "-R evil/repo", "--body=x\n-y"] {
        for repo in [github(), gitlab()] {
            let plain = every_action("x");
            for (action, safe) in every_action(text).iter().zip(&plain) {
                let Ok(call) = action_command(&repo, 5, action) else {
                    continue;
                };
                // The same words as for harmless text: only values after `=` or inside a path
                // may differ, and none of them starts a new argument.
                let safe = action_command(&repo, 5, safe).unwrap();
                assert_eq!(call.args.len(), safe.args.len(), "{action:?}");
                for (arg, was) in call.args.iter().zip(&safe.args) {
                    let flag = |a: &str| a.split_once('=').map_or(a, |(f, _)| f).to_string();
                    if was.starts_with('-') {
                        assert_eq!(flag(arg), flag(was), "{action:?}");
                    } else {
                        assert!(!arg.starts_with('-'), "{action:?}: {arg}");
                    }
                }
            }
        }
    }
}

#[test]
fn merge_and_approval_need_a_head_commit() {
    for head in ["", "  ", "--auto", "abc", "HEAD"] {
        let head = head.to_string();
        let method = MergeMethod::Squash;
        for action in [
            PrAction::Merge {
                method,
                head: head.clone(),
            },
            PrAction::EnableAutoMerge {
                method,
                head: head.clone(),
            },
            PrAction::Approve { head },
        ] {
            assert!(action_command(&github(), 5, &action).is_err(), "{action:?}");
            assert!(action_command(&gitlab(), 5, &action).is_err(), "{action:?}");
        }
    }
}

#[test]
fn refused_input() {
    let refused = |repo: &RepoId, action| action_command(repo, 5, &action).is_err();
    let merge = |method| PrAction::Merge {
        method,
        head: SHA.to_string(),
    };
    assert!(refused(&github(), merge(MergeMethod::FastForward)));
    assert!(refused(&gitlab(), merge(MergeMethod::Rebase)));
    for branch in ["main", "master", "a/../b", " "] {
        assert!(refused(&github(), PrAction::DeleteBranch(branch.into())));
    }
    for name in ["a,b", "!x", "-x", ""] {
        assert!(refused(&gitlab(), PrAction::AskReview(name.into())));
    }
    assert!(refused(
        &github(),
        PrAction::ResolveThread {
            id: "x\" }".into(),
            resolved: false
        }
    ));
    assert!(refused(&github(), PrAction::Comment(" \n".into())));
    assert!(refused(&github(), PrAction::SetTitle(String::new())));
}

#[test]
fn path_parts_are_encoded() {
    let call = |action| action_command(&github(), 5, &action).unwrap();
    assert_eq!(
        call(PrAction::RemoveLabel("a/b ?#..".into()))
            .args
            .last()
            .unwrap(),
        "repos/o/r/issues/5/labels/a%2Fb%20%3F%23%2E%2E"
    );
    assert_eq!(
        call(PrAction::DeleteBranch("feat/a#1".into()))
            .args
            .last()
            .unwrap(),
        "repos/o/r/git/refs/heads/feat/a%231"
    );
}

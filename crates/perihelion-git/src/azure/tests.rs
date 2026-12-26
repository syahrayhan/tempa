use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::fake_server::in_child;

#[test]
fn every_form_of_an_azure_address_names_the_same_repository() {
    let want = ("dev.azure.com", "acme/My Project/repo");
    for url in [
        "https://dev.azure.com/acme/My%20Project/_git/repo",
        "https://acme@dev.azure.com/acme/My%20Project/_git/repo",
        "git@ssh.dev.azure.com:v3/acme/My%20Project/repo",
        "ssh://git@ssh.dev.azure.com/v3/acme/My%20Project/repo",
    ] {
        let repo = crate::repo_of_remote(url).expect(url);
        assert_eq!((repo.domain.as_str(), repo.path.as_str()), want, "{url}");
    }
    for url in [
        "https://acme.visualstudio.com/Project/_git/repo",
        "https://acme.visualstudio.com/DefaultCollection/Project/_git/repo",
        "git@vs-ssh.visualstudio.com:v3/acme/Project/repo",
    ] {
        let repo = crate::repo_of_remote(url).expect(url);
        assert_eq!(repo.domain, "acme.visualstudio.com", "{url}");
        assert_eq!(repo.path, "Project/repo", "{url}");
    }
    let repo = crate::repo_of_remote("https://dev.azure.com/acme/My%20Project/_git/repo").unwrap();
    let url = web_url(&repo, 7);
    assert_eq!(
        url,
        "https://dev.azure.com/acme/My%20Project/_git/repo/pullrequest/7"
    );
    assert_eq!(RepoId::from_pr_url(&url), Some(repo));
    assert_eq!(crate::pr_number_from_url(&url), Some(7));
}

const AZ: &str = r#"
echo "$@" >> "$HOME/calls"
for last; do [ "$prev" = "--in-file" ] && cat "$last" >> "$HOME/sent" && echo >> "$HOME/sent"; prev="$last"; done
case "$*" in
  *"repos pr show"*) printf '%s' '{"pullRequestId":7,"title":"T","status":"active",
    "sourceRefName":"refs/heads/topic","targetRefName":"refs/heads/main",
    "repository":{"name":"repo"},"createdBy":{"uniqueName":"a@x.test"},"labels":null,
    "mergeStatus":"rejectedByPolicy","creationDate":"2026-01-01T00:00:00Z",
    "completionOptions":{"deleteSourceBranch":true,"transitionWorkItems":true,"bypassReason":null},
    "lastMergeSourceCommit":{"commitId":"abcdef0"},
    "reviewers":[{"uniqueName":"b@x.test","vote":10}]}' ;;
  *"repos pr policy list"*) printf '%s' '[
    {"status":"rejected","configuration":{"isEnabled":true,
      "type":{"id":"0609b952-1397-4640-95ec-e00a01b2c241","displayName":"Build"}}},
    {"status":"queued","configuration":{"isEnabled":true,"isBlocking":true,
      "type":{"id":"fa4e907d-c16b-4a4c-9dfa-4916e5d171ab","displayName":"Merge strategy"},
      "settings":{"allowSquash":true,"allowRebaseMerge":true}}}]' ;;
  *pullRequestLabels*) printf '%s' '{"value":[{"name":"offline"}]}' ;;
  *pullRequestCommits*) printf '%s' '{"value":[{"commitId":"abcdef0","comment":"One"}]}' ;;
  *pullRequestThreads*) printf '%s' '{"value":[
    {"id":1,"status":"active","threadContext":{"filePath":"/a.rs","rightFileStart":{"line":3}},
     "comments":[{"id":1,"content":"Why?","publishedDate":"2026-01-02T00:00:00Z",
       "author":{"uniqueName":"b@x.test"}}]},
    {"id":2,"comments":[{"id":1,"content":"pushed","commentType":"system"}]}]}' ;;
  *"--resource repositories "*"--http-method PATCH"*)
    if [ -e "$HOME/lose" ]; then echo "ERROR: The request timed out." >&2; exit 1; fi
    echo '{}' ;;
  *"account show"*) echo '"a@x.test"' ;;
  *) echo "[]" ;;
esac
"#;

#[test]
fn a_pull_request_is_read_and_completed_as_azure_takes_it() {
    let Some(home) = in_child(
        "azure::tests::a_pull_request_is_read_and_completed_as_azure_takes_it",
        &[("az", AZ)],
    ) else {
        return;
    };
    let repo = crate::repo_of_remote("https://dev.azure.com/acme/Project/_git/repo").unwrap();
    let dir: &Path = &home;
    let detail = Azure.detail(dir, &repo, 7).unwrap();
    // An approving vote of unknown age decides nothing, and a policy's refusal is no merge.
    assert_eq!(detail.decision, None);
    assert_eq!(detail.mergeable, Mergeability::Conflicting);
    assert_eq!(detail.labels[0].name, "offline");
    // The merge strategy policy is no check, and forbids all but two methods.
    assert_eq!(detail.checks.len(), 1);
    assert_eq!(detail.checks[0].status, CheckStatus::Failure);
    assert_eq!(
        detail.merge_methods,
        [MergeMethod::Squash, MergeMethod::Rebase]
    );
    assert_eq!(detail.commits[0].subject, "One");
    assert_eq!(detail.viewer, "a@x.test");
    let activity = Azure.activity(dir, &repo, 7).unwrap();
    assert_eq!(activity.threads[0].path, "a.rs");
    assert_eq!(activity.threads[0].line, Some(3));
    assert!(activity.comments.is_empty());
    // A comment is not sent: it is written on Azure's own page.
    let said = Azure.change(dir, &repo, 7, &PrAction::Comment("Hi".into()));
    assert!(matches!(said, Err(Error::InvalidInput(_))));

    let enable = |method: MergeMethod, head: &str| {
        let action = PrAction::EnableAutoMerge {
            method,
            head: head.into(),
        };
        Azure.change(dir, &repo, 7, &action)
    };
    let sent = || std::fs::read_to_string(home.join("sent")).unwrap_or_default();
    // Not the commit the reader saw: nothing is set.
    assert!(enable(MergeMethod::Rebase, "1234567").is_err());
    assert_eq!(sent(), "");
    enable(MergeMethod::Rebase, "abcdef0").unwrap();
    let body: Value = serde_json::from_str(sent().trim()).unwrap();
    // The plain rebase is forbidden here, and what was set already stays.
    assert_eq!(
        body,
        json!({"completionOptions": {
            "deleteSourceBranch": true,
            "transitionWorkItems": true,
            "mergeStrategy": "rebaseMerge",
        }})
    );
    let calls = std::fs::read_to_string(home.join("calls")).unwrap();
    let update = calls.lines().find(|call| call.contains("repos pr update"));
    let update = update.unwrap();
    assert!(update.contains("--auto-complete true"), "{update}");
    assert!(!update.contains("--squash"), "{update}");

    // Another method replaces the strategy too, which `--squash` would not.
    std::fs::remove_file(home.join("sent")).unwrap();
    enable(MergeMethod::Squash, "abcdef0").unwrap();
    let body: Value = serde_json::from_str(sent().trim()).unwrap();
    assert_eq!(body["completionOptions"]["mergeStrategy"], "squash");

    std::fs::remove_file(home.join("sent")).unwrap();
    std::fs::write(home.join("lose"), "").unwrap();
    let merge = PrAction::Merge {
        method: MergeMethod::Squash,
        head: "abcdef0".into(),
    };
    assert!(matches!(
        Azure.change(dir, &repo, 7, &merge),
        Err(Error::Unsure(_))
    ));
    let body: Value = serde_json::from_str(sent().trim()).unwrap();
    assert_eq!(body["status"], "completed");
    assert_eq!(body["lastMergeSourceCommit"]["commitId"], "abcdef0");
    assert_eq!(body["completionOptions"]["mergeStrategy"], "squash");
    assert_eq!(body["completionOptions"]["deleteSourceBranch"], true);
    let calls = std::fs::read_to_string(home.join("calls")).unwrap();
    // Sent once, on the repository's route: the project's `pullRequests` route only reads.
    let merges: Vec<&str> = calls
        .lines()
        .filter(|call| call.contains("--http-method PATCH"))
        .collect();
    assert_eq!(merges.len(), 3);
    assert!(
        merges[2].contains("repositoryId=repo/pullRequests/7 "),
        "{}",
        merges[2]
    );
    // Every call names the organization.
    for call in calls.lines().filter(|call| !call.starts_with("account")) {
        assert!(
            call.contains("--organization https://dev.azure.com/acme "),
            "{call}"
        );
    }
}

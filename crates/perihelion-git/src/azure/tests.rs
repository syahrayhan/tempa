use std::path::Path;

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
case "$*" in
  *"repos pr show"*) printf '%s' '{"pullRequestId":7,"title":"T","status":"active",
    "sourceRefName":"refs/heads/topic","targetRefName":"refs/heads/main",
    "repository":{"name":"repo"},"createdBy":{"uniqueName":"a@x.test"},
    "lastMergeSourceCommit":{"commitId":"abcdef0"},
    "reviewers":[{"uniqueName":"b@x.test","vote":-5}]}' ;;
  *"repos pr policy list"*) printf '%s' '[{"status":"rejected",
    "configuration":{"isEnabled":true,"type":{"displayName":"Build"}}}]' ;;
  *pullRequestCommits*) printf '%s' '{"value":[{"commitId":"abcdef0","comment":"One"}]}' ;;
  *pullRequestThreads*) printf '%s' '{"value":[
    {"id":1,"status":"active","threadContext":{"filePath":"/a.rs","rightFileStart":{"line":3}},
     "comments":[{"id":1,"content":"Why?","author":{"uniqueName":"b@x.test"}}]},
    {"id":2,"comments":[{"id":1,"content":"pushed","commentType":"system"}]}]}' ;;
  *"--resource pullRequests "*) echo "ERROR: The request timed out." >&2; exit 1 ;;
  *"account show"*) echo '"a@x.test"' ;;
  *) echo "[]" ;;
esac
"#;

#[test]
fn a_pull_request_is_read_and_a_lost_merge_is_not_sent_again() {
    let Some(home) = in_child(
        "azure::tests::a_pull_request_is_read_and_a_lost_merge_is_not_sent_again",
        &[("az", AZ)],
    ) else {
        return;
    };
    let repo = crate::repo_of_remote("https://dev.azure.com/acme/Project/_git/repo").unwrap();
    let dir: &Path = &home;
    let detail = Azure.detail(dir, &repo, 7).unwrap();
    assert_eq!(detail.decision, Some(ReviewDecision::ChangesRequested));
    assert_eq!(detail.checks[0].status, CheckStatus::Failure);
    assert_eq!(detail.commits[0].subject, "One");
    assert_eq!(detail.viewer, "a@x.test");
    let activity = Azure.activity(dir, &repo, 7).unwrap();
    assert_eq!(activity.threads[0].path, "a.rs");
    assert_eq!(activity.threads[0].line, Some(3));
    assert!(activity.comments.is_empty());
    // A comment is not sent: it is written on Azure's own page.
    let said = Azure.change(dir, &repo, 7, &PrAction::Comment("Hi".into()));
    assert!(matches!(said, Err(Error::InvalidInput(_))));
    let merge = PrAction::Merge {
        method: MergeMethod::Squash,
        head: "abcdef0".into(),
    };
    assert!(matches!(
        Azure.change(dir, &repo, 7, &merge),
        Err(Error::Unsure(_))
    ));
    let calls = std::fs::read_to_string(home.join("calls")).unwrap();
    assert_eq!(calls.matches("--http-method PATCH").count(), 1);
    // Every call names the organization.
    for call in calls.lines().filter(|call| !call.starts_with("account")) {
        assert!(
            call.contains("--organization https://dev.azure.com/acme "),
            "{call}"
        );
    }
}

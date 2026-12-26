//! Git integration for Perihelion: worktrees, change listing, diffs, hunk revert and shadow
//! checkpoints.
//!
//! Everything shells out to the system `git` binary (no libgit2). Each call runs
//! `git -C <dir> -c core.quotepath=off ...` with `GIT_TERMINAL_PROMPT=0` and `LC_ALL=C` (the content search reads letters as UTF-8),
//! never through a shell, and with paths passed as separate arguments after `--` (and literal
//! pathspecs). Failures are reported as [`Error`], carrying git's stderr. The API is
//! synchronous; call it from a background executor.
//!
//! Branches, per-file staging, staged commits, safe (never forced) pushes and GitHub/GitLab
//! pull request status and creation (through the `gh` / `glab` CLIs) are free functions too.
//!
//! Free functions such as [`status`] take any directory inside the work tree they operate on.

mod azure;
mod bitbucket;
mod bitbucket_dc;
mod branch;
mod carry;
mod changes;
mod checkpoint;
mod ci;
mod clone;
mod commit;
mod cursor_origin;
mod error;
#[cfg(test)]
mod fake_server;
mod feedback;
mod forge;
mod forgejo;
mod gh_auth;
mod git;
mod gitcafe;
mod hosts;
mod http;
mod issues;
mod items;
mod log;
mod merge_message;
mod patch;
mod pr;
mod pr_actions;
mod pr_activity;
mod pr_artifacts;
mod pr_checkout;
mod pr_detail;
mod pr_diff;
mod pr_list;
mod pr_review;
mod pr_stack;
mod pr_workflows;
mod publish;
mod push_hooks;
mod reactions;
mod repo;
mod rest;
mod safety;
mod search;
mod setup;
mod spotlight;
mod submodules;
mod sync;
mod tanstack;
mod writing;

pub use branch::{
    BranchInfo, checkout_branch, comparison_refs, create_branch, is_protected_branch,
    list_branches, sanitize_branch_name,
};
pub use carry::{CarriedChanges, carry_changes};
pub use changes::{
    ChangeKind, DiffRange, FileChange, branch_base, diff_all, diff_between, diff_file, diff_range,
    diff_since_branch_base, head_text, status,
};
pub use checkpoint::{
    Checkpoint, create_checkpoint, diff_since_checkpoint, list_checkpoints,
    prune_checkpoints_where, prune_old_checkpoints, restore_checkpoint,
};
pub use ci::{
    CiStatus, CiVerdict, actions_ids, check_failed, check_pending, ci_status, ci_verdict,
    failed_check_logs, parse_github_pr_with_head, parse_merge_facts, tail_log,
};
pub use clone::redact_urls;
pub use clone::{
    CloneProgress, CloneStage, clone_folder_name, clone_repository, clone_repository_path,
    parse_clone_url, without_credentials,
};
pub use commit::{
    auto_pull, commit_all, commit_staged, commit_subjects_since, commits_ahead_of_upstream,
    discard_file, fetch_origin, push_branch, stage_file, unstage_file,
};
pub use error::{Error, Result};
pub use feedback::{FeedbackItem, FeedbackKind, parse_github_feedback, pr_feedback};
pub use forge::{
    BitbucketAccounts, BitbucketToken, HostSignIn, HostTokens, ReadBitbucketToken, ReadHostToken,
    SOURCE_HOSTS, SourceHosts, host_sign_in, refresh_sign_ins, set_source_hosts,
};
pub use gh_auth::{
    GhAccounts, GhLogin, HostLogins, ReadToken, check_github_token, env_token_variable,
    gh_account_key, gh_agent_choices, gh_agent_token, gh_logins, gh_repository, is_github_dot_com,
    is_github_host, is_github_login, set_gh_accounts,
};
pub use git::{
    cancellable, cancelled, ignored_paths, is_git_available, is_ignored, run_with_input,
};
pub use git::{commit_of, head_branch};
pub use hosts::{HostCaps, host_caps, repo_caps};
pub use http::fetch_public;
pub use issues::{
    Assignee, IssueAction, IssueChoices, IssueComment, IssueDetail, IssueFacts, IssueFilter,
    IssueInfo, IssueState, Mine, NewIssue, Person, change_issue, create_issue, issue_choices,
    issue_comment_counts, issue_detail, list_issues, list_issues_in, list_open_issues,
    parse_github_issue_list, parse_gitlab_issue_list,
};
pub use items::{
    ItemRef, alias_refusal, origin_alias_refusal, origin_repo, origin_unsupported, page_repo,
    parse_commit_url, repo_of_remote,
};
pub use log::{COMMIT_LIMIT, CommitInfo, branch_commits, commit_diff, find_commit};
pub use patch::{
    DiffLine, DiffLineKind, FilePatch, Hunk, changes_from_patch, excerpt_patch, is_test_path,
    parse_patch, prefix_of, prefix_patch, revert_hunk, split_patch_sections,
    without_whitespace_changes,
};
pub use pr::{
    PrCheck, PrHost, PullRequestInfo, branch_pr_in, checkout_pr, create_pr, create_pr_from,
    create_pr_in, create_pr_into, current_pr, default_branch_of, detect_pr_host, list_open_prs,
    parse_github_pr, parse_github_pr_checks, parse_github_pr_list, parse_gitlab_mr, pr_checks,
    pr_comment, pr_host_from_url, pr_number_from_url, pr_of_number, push_for_pull_request,
    search_prs,
};
pub use pr_actions::{PrAction, run_pr_change, run_pr_change_with};
pub use pr_activity::{PrActivity, PrNote, PrReview, PrThread, pr_activity};
pub use pr_artifacts::{ArtifactContent, PrArtifact, PrArtifacts, pr_artifacts};
pub use pr_checkout::export_pr_head;
pub use pr_detail::{
    CheckStatus, ChecksState, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel,
    PrState, PrimaryControl, RepoId, ReviewDecision, ReviewOutcome, Reviewer, check_summary,
    checks_state, pr_detail, pr_detail_in, primary_control,
};
pub use pr_diff::{OmittedPatch, PrDiff, pr_diff};
pub use pr_list::{PrRow, list_pr_rows, viewer_login};
pub use pr_review::{
    DraftComment, Posted, ReviewError, ReviewResult, ReviewSubmission, Verdict,
    check_review_thread, line_draft, moved_drafts, pr_collaborators, pr_labels, reply_to_thread,
    submit_review,
};
pub use pr_stack::{
    LayerState, PrStack, StackLayer, StackMerge, StackPlace, merge_stack, pr_stack,
    pr_stack_places, rebase_stack,
};
pub use publish::{
    Publication, PublishHost, PublishProtocol, Published, init_repository, publish,
    publish_repository, publish_server, scaffold_repository,
};
pub use push_hooks::{asks_to_push, pre_push_hook};
pub use reactions::{
    IssueReactions, Reactable, Reaction, ReactionCount, issue_reactions, pr_reactions,
};
pub use repo::{
    Repo, Worktree, branch_exists, only_on_branch, remote_branch_exists, repair_worktrees,
};
pub use safety::{
    WorktreeSafety, branch_holding_head, branch_is_safe, branch_tip, git_dir, holds_only_checkout,
    holds_repository, is_removable, keep_branch, no_local_work, unlock_initializing,
    unreferenced_commits, worktree_safety,
};
pub use search::{
    ContentMatches, ContentQuery, LineMatch, MAX_FILES, MAX_MATCHES, PatternError, list_files,
    pattern_error, search_contents,
};
pub use setup::{Checkout, committed_file, init_submodules};
pub use spotlight::{SpotlightRecord, spotlight_off, spotlight_on};
pub use submodules::held_below;
pub use sync::{
    BaseMerge, conflicted_files, files_with_conflict_markers, finish_merge, merge_base_in,
    merge_in_progress,
};
pub use writing::{
    ChangeContext, commit_context, is_secret_path, pull_request_template, range_context,
    recent_commit_subjects, rename_unpushed_branch, unpushed,
};

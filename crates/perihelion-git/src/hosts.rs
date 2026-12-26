//! What each host can do, T3 Code's capability list as far as Perihelion offers it. The pages
//! and the agent's tools ask here, so that nothing a host lacks is offered.

use crate::pr::PrHost;
use crate::pr_detail::RepoId;

/// The abilities that differ between hosts; what every host with pull requests does
/// (read, comment, merge, close) is not listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCaps {
    /// Pull requests are read and changed at all.
    pub pull_requests: bool,
    /// Comments, approvals and reviews can be written from here.
    pub comment: bool,
    /// Labels are put on and taken off from here.
    pub labels: bool,
    pub issues: bool,
    /// Issues are opened, edited, closed and commented on from here, not only read.
    pub issue_writes: bool,
    /// A review can comment on lines of the diff.
    pub line_comments: bool,
    /// A review can ask for changes, not only comment or approve.
    pub request_changes: bool,
    /// A conversation on a line can be answered.
    pub reply: bool,
    /// A conversation can be resolved.
    pub resolve: bool,
    pub reactions: bool,
    /// Someone is asked for a review from here.
    pub ask_review: bool,
    /// The host says who belongs to the project beside a comment.
    pub membership: bool,
    /// A closed pull request can be opened again.
    pub reopen: bool,
    pub draft: bool,
    /// A merged pull request can be reverted by a new one.
    pub revert: bool,
    pub delete_branch: bool,
    /// Review comments can be sent to the chat, and checks and comments fixed on their own.
    pub feedback: bool,
    pub artifacts: bool,
    pub stacks: bool,
}

/// What `host` can do.
pub fn host_caps(host: PrHost) -> HostCaps {
    let all = HostCaps {
        pull_requests: true,
        comment: true,
        labels: true,
        issues: true,
        issue_writes: true,
        line_comments: true,
        request_changes: true,
        reply: true,
        resolve: true,
        reactions: true,
        ask_review: true,
        membership: true,
        reopen: true,
        draft: true,
        revert: true,
        delete_branch: true,
        feedback: true,
        artifacts: true,
        stacks: true,
    };
    match host {
        PrHost::GitHub => all,
        PrHost::GitLab => HostCaps {
            request_changes: false,
            membership: false,
            revert: false,
            delete_branch: false,
            feedback: false,
            artifacts: false,
            stacks: false,
            ..all
        },
        // Forgejo's API has no thread replies and no resolution.
        PrHost::Forgejo => HostCaps {
            reply: false,
            resolve: false,
            membership: false,
            revert: false,
            delete_branch: false,
            feedback: false,
            artifacts: false,
            stacks: false,
            ..all
        },
        // Cloud's words; [`repo_caps`] adds what a Data Center server does beyond them.
        PrHost::Bitbucket => HostCaps {
            labels: false,
            issues: false,
            issue_writes: false,
            reactions: false,
            membership: false,
            reopen: false,
            revert: false,
            delete_branch: false,
            feedback: false,
            artifacts: false,
            stacks: false,
            ..all
        },
        // T3 Code's list: the conversation is written on Azure's own pages.
        PrHost::AzureDevOps => HostCaps {
            comment: false,
            labels: false,
            issues: false,
            issue_writes: false,
            line_comments: false,
            request_changes: false,
            reply: false,
            resolve: false,
            reactions: false,
            membership: false,
            revert: false,
            delete_branch: false,
            feedback: false,
            artifacts: false,
            stacks: false,
            ..all
        },
        // T3 Code's list: issues are only read, and no comment goes on a line. Its stacks are
        // not read here.
        PrHost::GitCafe => HostCaps {
            issue_writes: false,
            line_comments: false,
            membership: false,
            revert: false,
            delete_branch: false,
            feedback: false,
            artifacts: false,
            stacks: false,
            ..all
        },
        // T3 Code's list. Its stacks are not read here.
        PrHost::TanStackSource => HostCaps {
            reactions: false,
            membership: false,
            revert: false,
            delete_branch: false,
            feedback: false,
            artifacts: false,
            stacks: false,
            ..all
        },
        // T3 Code's list: no issues, no labels, nobody is asked for a review.
        PrHost::CursorOrigin => HostCaps {
            labels: false,
            issues: false,
            issue_writes: false,
            reactions: false,
            ask_review: false,
            membership: false,
            revert: false,
            delete_branch: false,
            feedback: false,
            artifacts: false,
            stacks: false,
            ..all
        },
        PrHost::Other => HostCaps::default(),
    }
}

/// [`host_caps`] for the server `repo` is on: Bitbucket has two editions.
pub fn repo_caps(repo: &RepoId) -> HostCaps {
    let caps = host_caps(repo.host);
    match repo.host {
        PrHost::Bitbucket if repo.domain != "bitbucket.org" => HostCaps {
            reopen: true,
            delete_branch: true,
            ..caps
        },
        _ => caps,
    }
}

impl PrHost {
    /// The name the pages show.
    pub fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::Forgejo => "Forgejo",
            Self::AzureDevOps => "Azure DevOps",
            Self::GitCafe => "GitCafe",
            Self::TanStackSource => "TanStack Source",
            Self::CursorOrigin => "Cursor Origin",
            Self::Other => "Git",
        }
    }
}

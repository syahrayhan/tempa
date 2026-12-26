//! What each host can do, T3 Code's capability list as far as Perihelion offers it. The pages
//! and the agent's tools ask here, so that nothing a host lacks is offered.

use crate::pr::PrHost;

/// The abilities that differ between hosts; what every host with pull requests does
/// (read, comment, merge, close) is not listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCaps {
    /// Pull requests are read and changed at all.
    pub pull_requests: bool,
    pub issues: bool,
    /// A review can ask for changes, not only comment or approve.
    pub request_changes: bool,
    /// A conversation on a line can be answered.
    pub reply: bool,
    /// A conversation can be resolved.
    pub resolve: bool,
    pub reactions: bool,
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
        issues: true,
        request_changes: true,
        reply: true,
        resolve: true,
        reactions: true,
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
        PrHost::Bitbucket | PrHost::AzureDevOps | PrHost::Other => HostCaps::default(),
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
            Self::Other => "Git",
        }
    }
}

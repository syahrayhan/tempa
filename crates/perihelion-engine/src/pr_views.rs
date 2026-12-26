//! How the pull request and issue lists are filtered and sorted, and the saved views of that.

use serde::{Deserialize, Serialize};

/// Which pull requests the list asks the host for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrListState {
    #[default]
    Open,
    Closed,
    Merged,
    All,
}

impl PrListState {
    /// The word the host CLIs take.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
            Self::All => "all",
        }
    }
}

/// The order of the list, T3 Code's. "Shown" orders only what came back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrListSort {
    #[default]
    Ready,
    Blocked,
    Updated,
    Newest,
    Oldest,
    Largest,
    Smallest,
}

/// Whose pull requests are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrInvolvement {
    #[default]
    All,
    Reviewing,
    Authored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftFilter {
    Only,
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewFilter {
    Approved,
    ChangesRequested,
    ReviewRequired,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChecksFilter {
    Passing,
    Failing,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrListFilter {
    pub state: PrListState,
    pub query: String,
    pub sort: PrListSort,
    pub involvement: PrInvolvement,
    pub draft: Option<DraftFilter>,
    pub review: Option<ReviewFilter>,
    pub checks: Option<ChecksFilter>,
    pub author: Option<String>,
    /// A pull request has all of them.
    pub labels: Vec<String>,
    /// A project's id.
    pub project: Option<String>,
    /// A host's name, such as `github.com`.
    pub host: Option<String>,
}

/// A named filter and sort, kept on this device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPrView {
    pub name: String,
    pub filter: PrListFilter,
}

/// What the signed-in account has to do with the listed issues.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueWho {
    #[default]
    All,
    Assigned,
    Authored,
    Mentioned,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IssueListFilter {
    /// `Merged` is not one of an issue's.
    pub state: PrListState,
    pub who: IssueWho,
    pub query: String,
    pub labels: Vec<String>,
    /// A name or login, besides what `who` says.
    pub assignee: Option<String>,
    /// Newest first instead of the most recently updated first.
    pub newest: bool,
    /// Projects left out, so that one added later shows.
    pub hidden_projects: Vec<String>,
    pub host: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedIssueView {
    pub name: String,
    pub filter: IssueListFilter,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_saved_before_the_filters_grew_still_reads() {
        let old = r#"{"name":"Mine","filter":{"state":"closed","query":"sync","sort":"newest"}}"#;
        let view: SavedPrView = serde_json::from_str(old).unwrap();
        assert_eq!(view.filter.state, PrListState::Closed);
        assert_eq!(view.filter.sort, PrListSort::Newest);
        assert_eq!(view.filter.involvement, PrInvolvement::All);
        assert_eq!(view.filter.project, None);
    }
}

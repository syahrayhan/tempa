//! How the pull request list is filtered and sorted, and the saved views of that.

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

/// The order of the list. "Shown" orders only what came back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrListSort {
    #[default]
    Newest,
    Oldest,
    Updated,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrListFilter {
    pub state: PrListState,
    pub query: String,
    pub sort: PrListSort,
}

/// A named filter and sort, kept on this device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPrView {
    pub name: String,
    pub filter: PrListFilter,
}

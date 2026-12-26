//! What a page's column shows.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListTab {
    PullRequests,
    Issues,
}

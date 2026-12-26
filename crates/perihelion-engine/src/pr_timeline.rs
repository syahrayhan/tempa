//! What happened on a pull request, in order.

use perihelion_git::{PrActivity, PrCommit, PrDetail, PrNote, PrReview, PrThread};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineEvent<'a> {
    Opened {
        author: &'a str,
        at: &'a str,
    },
    Commit(&'a PrCommit),
    Review {
        review: &'a PrReview,
        /// It was given on a commit that is no longer the head.
        stale: bool,
    },
    Comment(&'a PrNote),
    Thread(&'a PrThread),
    Merged {
        at: &'a str,
    },
    Closed {
        at: &'a str,
    },
}

impl<'a> TimelineEvent<'a> {
    /// When it happened, as the host wrote it.
    pub fn at(self) -> &'a str {
        match self {
            Self::Opened { at, .. } | Self::Merged { at } | Self::Closed { at } => at,
            Self::Commit(commit) => &commit.at,
            Self::Review { review, .. } => &review.note.at,
            Self::Comment(note) => &note.at,
            Self::Thread(thread) => thread.notes.first().map_or("", |note| &note.at),
        }
    }

    /// Orders events of the same moment the way they follow each other.
    fn rank(self) -> u8 {
        match self {
            Self::Opened { .. } => 0,
            Self::Commit(_) => 1,
            Self::Thread(_) => 2,
            Self::Comment(_) => 3,
            Self::Review { .. } => 4,
            Self::Merged { .. } => 5,
            Self::Closed { .. } => 6,
        }
    }
}

/// Every event of `detail` and, once it is read, of its conversation. A review that only
/// commented and said nothing is not one.
pub fn timeline<'a>(
    detail: &'a PrDetail,
    activity: Option<&'a PrActivity>,
    newest_first: bool,
) -> Vec<TimelineEvent<'a>> {
    let mut events = vec![TimelineEvent::Opened {
        author: &detail.author,
        at: &detail.created_at,
    }];
    events.extend(detail.commits.iter().map(TimelineEvent::Commit));
    if let Some(activity) = activity {
        events.extend(
            activity
                .threads
                .iter()
                .filter(|thread| !thread.notes.is_empty())
                .map(TimelineEvent::Thread),
        );
        events.extend(activity.comments.iter().map(TimelineEvent::Comment));
        events.extend(
            activity
                .reviews
                .iter()
                .filter(|review| {
                    use perihelion_git::ReviewOutcome::Commented;
                    !review.note.body.trim().is_empty()
                        || !matches!(review.outcome, None | Some(Commented))
                })
                .map(|review| TimelineEvent::Review {
                    review,
                    stale: review
                        .commit
                        .as_ref()
                        .is_some_and(|commit| *commit != detail.info.head_sha),
                }),
        );
    }
    match (&detail.merged_at, &detail.closed_at) {
        (Some(at), _) => events.push(TimelineEvent::Merged { at }),
        (None, Some(at)) => events.push(TimelineEvent::Closed { at }),
        _ => {}
    }
    // GitLab sends offsets, so the text does not sort.
    events.sort_by_cached_key(|event| {
        let at = OffsetDateTime::parse(event.at(), &Rfc3339).ok();
        (at, event.rank())
    });
    if newest_first {
        events.reverse();
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_git::{Mergeability, PrHost, PrState, PullRequestInfo, RepoId, ReviewOutcome};

    fn sample() -> PrDetail {
        PrDetail {
            info: PullRequestInfo {
                host: PrHost::GitHub,
                number: 1,
                title: "t".into(),
                url: "https://github.com/o/r/pull/1".into(),
                state: "OPEN".into(),
                is_draft: false,
                head_branch: "f".into(),
                base_branch: "main".into(),
                head_sha: "new".into(),
                ended_at: String::new(),
            },
            state: PrState::Open,
            repository: RepoId::from_pr_url("https://github.com/o/r/pull/1").unwrap(),
            is_private: false,
            body: String::new(),
            author: "ana".into(),
            viewer: "ben".into(),
            created_at: "2026-01-01T10:00:00Z".into(),
            updated_at: "2026-01-01T10:00:00Z".into(),
            merged_at: None,
            closed_at: None,
            is_fork: false,
            additions: 0,
            deletions: 0,
            changed_files: 0,
            labels: Vec::new(),
            reviewers: Vec::new(),
            decision: None,
            mergeable: Mergeability::Mergeable,
            behind_base: false,
            workflows_waiting: 0,
            checks: Vec::new(),
            checks_truncated: false,
            commits: Vec::new(),
            commits_truncated: false,
            auto_merge: None,
            can_auto_merge: false,
            merge_methods: Vec::new(),
            can_write: true,
        }
    }

    #[test]
    fn events_are_ordered_in_time_and_a_review_of_an_older_commit_is_stale() {
        let mut detail = sample();
        detail.merged_at = Some("2026-01-03T00:00:00Z".into());
        detail.closed_at = detail.merged_at.clone();
        detail.commits = vec![PrCommit {
            oid: "c".into(),
            subject: "s".into(),
            author: "a".into(),
            // 09:00 UTC, though it sorts after 10:00 as text.
            at: "2026-01-01T11:00:00+02:00".into(),
        }];
        let review = |id: &str, outcome| PrReview {
            note: PrNote {
                id: id.into(),
                author: "bo".into(),
                is_bot: false,
                trusted: true,
                body: String::new(),
                url: String::new(),
                at: "2026-01-01T10:00:00Z".into(),
            },
            outcome: Some(outcome),
            commit: Some("old".into()),
        };
        let activity = PrActivity {
            reviews: vec![
                review("r", ReviewOutcome::Approved),
                review("quiet", ReviewOutcome::Commented),
            ],
            ..PrActivity::default()
        };
        let oldest = timeline(&detail, Some(&activity), false);
        assert!(matches!(
            oldest[..],
            [
                TimelineEvent::Commit(_),
                TimelineEvent::Opened { .. },
                TimelineEvent::Review { stale: true, .. },
                TimelineEvent::Merged { .. },
            ]
        ));
        let newest = timeline(&detail, Some(&activity), true);
        assert!(matches!(newest[0], TimelineEvent::Merged { .. }));
        // Without the conversation, what the detail knows is still there.
        assert_eq!(timeline(&detail, None, false).len(), 3);
    }
}

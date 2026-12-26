//! The lines of the Linked items tab: a chat's linked pull requests and issues with what
//! was last read of each pull request, stacked by their branches and sorted. Nothing here
//! asks a host; it keeps what other reads found.

use std::collections::HashMap;

use perihelion_core::ThreadId;
use perihelion_git::{
    ChecksState, ItemRef, Mergeability, PrDetail, PrState, PullRequestInfo, ReviewDecision,
    checks_state,
};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::Result;
use crate::linked::LinkedItem;

/// What the last reads of a linked pull request said. Empty until one was made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PullSeen {
    /// "OPEN", "MERGED" or "CLOSED".
    pub state: String,
    pub draft: bool,
    pub conflicting: bool,
    pub checks_passing: bool,
    pub checks_failing: bool,
    pub approved: bool,
    pub changes_requested: bool,
    pub head: String,
    pub base: String,
}

impl PullSeen {
    /// Takes what a short read says and keeps the rest.
    pub(crate) fn take_info(&mut self, info: &PullRequestInfo) {
        self.state.clone_from(&info.state);
        self.draft = info.is_draft;
        self.head.clone_from(&info.head_branch);
        self.base.clone_from(&info.base_branch);
    }

    pub(crate) fn take_detail(&mut self, detail: &PrDetail) {
        self.take_info(&detail.info);
        self.state = match detail.state {
            PrState::Open | PrState::Draft => "OPEN",
            PrState::Merged => "MERGED",
            PrState::Closed => "CLOSED",
        }
        .into();
        self.draft = detail.state == PrState::Draft;
        self.conflicting = detail.mergeable == Mergeability::Conflicting;
        let checks = checks_state(&detail.checks);
        self.checks_passing = checks == Some(ChecksState::Passing);
        self.checks_failing = checks == Some(ChecksState::Failing);
        self.approved = detail.decision == Some(ReviewDecision::Approved);
        self.changes_requested = detail.decision == Some(ReviewDecision::ChangesRequested);
    }

    /// Not read counts as open, as in T3 Code.
    pub fn is_open(&self) -> bool {
        !matches!(self.state.as_str(), "MERGED" | "CLOSED")
    }

    fn readiness(&self) -> u64 {
        let ready = self.checks_passing && self.approved;
        match () {
            () if self.conflicting => 4,
            () if !self.is_open() => 3,
            () if self.draft => 2,
            () if ready => 0,
            () if self.checks_passing => 1,
            () => 2,
        }
    }

    fn author_priority(&self) -> u64 {
        match () {
            () if !self.is_open() => 6,
            () if self.conflicting => 0,
            () if self.changes_requested => 1,
            () if self.checks_failing => 2,
            () if self.draft => 3,
            () if self.checks_passing && self.approved => 5,
            () => 4,
        }
    }
}

/// The orders of the pull requests, as T3 Code words them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkedSort {
    Readiness,
    Blocked,
    #[default]
    Updated,
    Number,
}

impl LinkedSort {
    pub const ALL: [Self; 4] = [Self::Readiness, Self::Blocked, Self::Updated, Self::Number];

    pub fn label(self) -> &'static str {
        match self {
            Self::Readiness => "Merge readiness",
            Self::Blocked => "Blocked on me",
            Self::Updated => "Recently updated",
            Self::Number => "Number",
        }
    }
}

const SORT_KEY: &str = "linked_sort";

/// One linked pull request or issue, as the tab draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedLine {
    pub item: LinkedItem,
    /// `owner/name` of its repository, for a forge's address.
    pub repository: String,
    pub linked_at: i64,
    pub from_branch: bool,
    pub seen: PullSeen,
    /// How far up its stack it sits.
    pub depth: usize,
    /// The number of pull requests in its stack, on the bottom one of two or more.
    pub stack: Option<usize>,
}

/// Puts each pull request under the one whose branch it merges into, in the same
/// repository, and returns the chains. A branch with several open ones is no parent.
fn chains(pulls: &[LinkedLine]) -> Vec<Vec<(usize, usize)>> {
    let key = |line: &LinkedLine, branch: &str| {
        let repository = ItemRef::parse(&line.item.url).map(|named| named.repo.slug());
        (repository, branch.to_owned())
    };
    let mut heads: HashMap<_, Vec<usize>> = HashMap::new();
    for (ix, line) in pulls.iter().enumerate() {
        // From `main` into `main` comes from a fork, whose `main` is nobody's base here.
        if !line.seen.head.is_empty() && line.seen.head != line.seen.base {
            heads
                .entry(key(line, &line.seen.head))
                .or_default()
                .push(ix);
        }
    }
    let parent = |ix: usize| {
        let line = &pulls[ix];
        let found = heads.get(&key(line, &line.seen.base))?;
        let only = match found.as_slice() {
            [one] => Some(*one),
            several => {
                let mut open = several.iter().filter(|ix| pulls[**ix].seen.is_open());
                open.next().copied().filter(|_| open.next().is_none())
            }
        };
        only.filter(|parent| *parent != ix)
    };
    let mut children = vec![Vec::new(); pulls.len()];
    let mut roots = Vec::new();
    for ix in 0..pulls.len() {
        match parent(ix) {
            Some(parent) => children[parent].push(ix),
            None => roots.push(ix),
        }
    }
    // Ones that name each other as base have no root; each still gets its line.
    let mut placed = vec![false; pulls.len()];
    let mut chains = Vec::new();
    for root in roots.into_iter().chain(0..pulls.len()) {
        let mut chain = Vec::new();
        let mut pending = vec![(root, 0)];
        while let Some((ix, depth)) = pending.pop() {
            if std::mem::replace(&mut placed[ix], true) {
                continue;
            }
            chain.push((ix, depth));
            pending.extend(children[ix].iter().rev().map(|child| (*child, depth + 1)));
        }
        if !chain.is_empty() {
            chains.push(chain);
        }
    }
    chains
}

/// The pull requests in the order of `sort`, and how many chains they make. A chain
/// stays together. "Recently updated" is the newest link first.
fn arrange(pulls: Vec<LinkedLine>, sort: LinkedSort) -> (Vec<LinkedLine>, usize) {
    let mut chains = chains(&pulls);
    let newest = |chain: &[(usize, usize)]| chain.iter().map(|(ix, _)| pulls[*ix].linked_at).max();
    chains.sort_by_key(|chain| std::cmp::Reverse(newest(chain)));
    let rank = |ix: usize| match sort {
        LinkedSort::Readiness => pulls[ix].seen.readiness(),
        LinkedSort::Blocked => pulls[ix].seen.author_priority(),
        LinkedSort::Number => pulls[ix].item.number,
        LinkedSort::Updated => 0,
    };
    if sort != LinkedSort::Updated {
        chains.sort_by_cached_key(|chain| {
            let repository = if sort == LinkedSort::Number {
                pulls[chain[0].0].repository.clone()
            } else {
                String::new()
            };
            (repository, chain.iter().map(|(ix, _)| rank(*ix)).min())
        });
    }
    let count = chains.len();
    let mut pulls: Vec<Option<LinkedLine>> = pulls.into_iter().map(Some).collect();
    let lines = chains
        .into_iter()
        .flat_map(|chain| {
            let size = chain.len();
            chain
                .into_iter()
                .enumerate()
                .map(move |(at, (ix, depth))| (ix, depth, (at == 0 && size > 1).then_some(size)))
        })
        .filter_map(|(ix, depth, stack)| {
            let line = pulls[ix].take()?;
            Some(LinkedLine {
                depth,
                stack,
                ..line
            })
        })
        .collect();
    (lines, count)
}

/// What the Linked items tab lists.
#[derive(Debug, Default)]
pub struct LinkedList {
    pub issues: Vec<LinkedLine>,
    pub pulls: Vec<LinkedLine>,
    /// More than one gives the sort menu.
    pub chains: usize,
}

impl Engine {
    pub fn linked_list(&self, thread_id: &ThreadId, sort: LinkedSort) -> Result<LinkedList> {
        let (mut issues, mut pulls) = (Vec::new(), Vec::new());
        for (item, link) in self.linked_with_links(thread_id)? {
            let repository = ItemRef::parse(&item.url)
                .map(|named| named.repo.path)
                .unwrap_or_default();
            let mut seen = link.seen;
            // Settling read it before the tab was there, and never reads a merged one again.
            if seen.state.is_empty() {
                seen.state = link.state;
            }
            let line = LinkedLine {
                repository,
                linked_at: link.linked_at,
                from_branch: link.from_branch,
                seen,
                depth: 0,
                stack: None,
                item,
            };
            if line.item.issue {
                issues.push(line);
            } else {
                pulls.push(line);
            }
        }
        let (pulls, chains) = arrange(pulls, sort);
        Ok(LinkedList {
            issues,
            pulls,
            chains,
        })
    }

    pub fn linked_sort(&self) -> LinkedSort {
        let saved = self.store().get_setting(SORT_KEY).ok().flatten();
        LinkedSort::ALL
            .into_iter()
            .find(|sort| saved.as_deref() == Some(sort.label()))
            .unwrap_or_default()
    }

    pub fn set_linked_sort(&self, sort: LinkedSort) -> Result<()> {
        Ok(self.store().set_setting(SORT_KEY, sort.label())?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull(number: u64, head: &str, base: &str, linked_at: i64) -> LinkedLine {
        LinkedLine {
            item: LinkedItem {
                url: format!("https://github.com/o/r/pull/{number}"),
                number,
                issue: false,
                title: String::new(),
            },
            repository: "o/r".into(),
            linked_at,
            from_branch: false,
            seen: PullSeen {
                head: head.into(),
                base: base.into(),
                ..PullSeen::default()
            },
            depth: 0,
            stack: None,
        }
    }

    fn shape(lines: &[LinkedLine]) -> Vec<(u64, usize, Option<usize>)> {
        lines
            .iter()
            .map(|line| (line.item.number, line.depth, line.stack))
            .collect()
    }

    #[test]
    fn pull_requests_stack_by_branch_and_a_stack_sorts_as_one() {
        let mut pulls = vec![
            pull(3, "c", "b", 1),
            pull(1, "a", "main", 2),
            pull(2, "b", "a", 3),
            pull(9, "z", "main", 9),
            // Each names the other: neither is lost.
            pull(4, "x", "y", 0),
            pull(5, "y", "x", 0),
        ];
        let (lines, chains) = arrange(pulls.clone(), LinkedSort::Updated);
        assert_eq!(chains, 3);
        assert_eq!(
            shape(&lines),
            [
                (9, 0, None),
                (1, 0, Some(3)),
                (2, 1, None),
                (3, 2, None),
                (4, 0, Some(2)),
                (5, 1, None),
            ]
        );
        // The stack's ready member brings all of it forward.
        pulls[0].seen.checks_passing = true;
        pulls[0].seen.approved = true;
        let (lines, _) = arrange(pulls.clone(), LinkedSort::Readiness);
        assert_eq!(lines[0].item.number, 1);
        pulls[3].seen.conflicting = true;
        let (lines, _) = arrange(pulls.clone(), LinkedSort::Blocked);
        assert_eq!(lines[0].item.number, 9);
        let (lines, _) = arrange(pulls, LinkedSort::Number);
        assert_eq!(lines[0].item.number, 1);
        // Another server's repository of the same name, and a fork's `main`, are no parents.
        let mut elsewhere = pull(7, "a", "main", 1);
        elsewhere.item.url = "https://gitlab.com/o/r/-/merge_requests/7".into();
        let apart = vec![elsewhere, pull(8, "main", "main", 1), pull(2, "b", "a", 1)];
        assert_eq!(arrange(apart, LinkedSort::Updated).1, 3);
    }

    #[test]
    fn what_a_branch_read_said_is_kept_for_the_tab_and_old_records_read() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let id = ThreadId::from("t".to_owned());
        let url = "https://github.com/o/r/pull/1";
        // A record from before the tab.
        let old = format!(
            r#"{{"items":[{{"url":"{url}","number":1,"issue":false}}],
                "pulls":{{"{url}":{{"linked_at":5}}}}}}"#
        );
        engine
            .store()
            .set_setting(&crate::linked::link_key(&id), &old)
            .unwrap();
        let list = engine.linked_list(&id, LinkedSort::Updated).unwrap();
        assert_eq!(list.pulls[0].seen, PullSeen::default());
        assert!(list.pulls[0].seen.is_open());
        // Settling saw it merged before the tab was there.
        engine.change_pull_link(&id, url, |link| link.state = "MERGED".into());
        let list = engine.linked_list(&id, LinkedSort::Updated).unwrap();
        assert!(!list.pulls[0].seen.is_open());
        engine.change_pull_link(&id, url, |link| link.state.clear());
        engine.note_pull(&id, url, |seen| seen.state = "MERGED".into());
        let list = engine.linked_list(&id, LinkedSort::Updated).unwrap();
        assert!(!list.pulls[0].seen.is_open());
        assert_eq!(list.pulls[0].linked_at, 5);

        assert_eq!(engine.linked_sort(), LinkedSort::Updated);
        engine.set_linked_sort(LinkedSort::Number).unwrap();
        assert_eq!(engine.linked_sort(), LinkedSort::Number);
    }
}

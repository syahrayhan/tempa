//! The "Pull requests" page over all projects, as T3 Code has it: which folders it reads,
//! and how the rows read from them are filtered, sorted and grouped.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use perihelion_core::ProjectId;
use perihelion_git::{ChecksState, PrHost, PrRow, RepoId, ReviewDecision};

use crate::pr_views::{
    ChecksFilter, DraftFilter, PrInvolvement, PrListFilter, PrListSort, ReviewFilter,
};
use crate::{Engine, Result};

/// A folder whose repository a page reads: a project's own, or one linked to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageSource {
    pub project: ProjectId,
    pub project_name: String,
    pub folder: PathBuf,
}

/// A listed pull request and where it came from. Its number names it only with `repo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrEntry {
    pub source: PageSource,
    pub repo: RepoId,
    pub row: PrRow,
}

impl PrEntry {
    /// Whether both are one pull request: the repository and the number.
    #[must_use]
    pub fn is(&self, repo: &RepoId, number: u64) -> bool {
        self.row.info.number == number && self.repo.same(repo)
    }
}

/// The signed-in login on each server, by the server's name in lower case.
pub type Viewers = HashMap<String, String>;

/// A heading of the list and, under it, rows by their place in what was passed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrGroup {
    /// Empty when the list has one group.
    pub label: &'static str,
    pub rows: Vec<usize>,
}

fn viewer<'a>(entry: &PrEntry, viewers: &'a Viewers) -> Option<&'a str> {
    viewers
        .get(&entry.repo.domain.to_ascii_lowercase())
        .map(String::as_str)
}

fn authored(entry: &PrEntry, viewers: &Viewers) -> bool {
    viewer(entry, viewers).is_some_and(|me| entry.row.author.eq_ignore_ascii_case(me))
}

pub fn review_requested(entry: &PrEntry, viewers: &Viewers) -> bool {
    viewer(entry, viewers).is_some_and(|me| {
        entry
            .row
            .review_requests
            .iter()
            .any(|who| who.eq_ignore_ascii_case(me))
    })
}

/// Whether the row holds every word typed, each also as a part of a word.
pub fn says(entry: &PrEntry, text: &str) -> bool {
    let all = format!(
        "#{} {} {} {} {}",
        entry.row.info.number,
        entry.row.info.title,
        entry.row.author,
        entry.row.info.head_branch,
        entry.repo.path,
    )
    .to_lowercase();
    text.to_lowercase()
        .split_whitespace()
        .all(|word| all.contains(word))
}

/// Whether `entry` passes `filter`. GitLab's list has no review or check results, so those
/// two are left out for its merge requests.
fn passes(entry: &PrEntry, filter: &PrListFilter, viewers: &Viewers) -> bool {
    let row = &entry.row;
    let github = entry.repo.host == PrHost::GitHub;
    let holds = |wanted: &String| {
        row.labels
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(wanted))
    };
    let review = match filter.review {
        Some(wanted) if github => {
            row.review
                == match wanted {
                    ReviewFilter::Approved => Some(ReviewDecision::Approved),
                    ReviewFilter::ChangesRequested => Some(ReviewDecision::ChangesRequested),
                    ReviewFilter::ReviewRequired => Some(ReviewDecision::ReviewRequired),
                    ReviewFilter::None => None,
                }
        }
        _ => true,
    };
    // A pull request without checks passes, as in T3 Code.
    let checks = match (filter.checks, row.checks) {
        (Some(ChecksFilter::Passing), Some(state)) => state == ChecksState::Passing,
        (Some(ChecksFilter::Failing), Some(state)) => state == ChecksState::Failing,
        _ => true,
    };
    let involvement = match filter.involvement {
        PrInvolvement::All => true,
        PrInvolvement::Authored => authored(entry, viewers),
        PrInvolvement::Reviewing => review_requested(entry, viewers),
    };
    involvement
        && review
        && checks
        && filter
            .draft
            .is_none_or(|draft| row.info.is_draft == (draft == DraftFilter::Only))
        && filter
            .author
            .as_ref()
            .is_none_or(|author| row.author.eq_ignore_ascii_case(author))
        && filter.labels.iter().all(holds)
        && filter
            .project
            .as_ref()
            .is_none_or(|project| entry.source.project.as_str() == project)
        && filter
            .host
            .as_ref()
            .is_none_or(|host| entry.repo.domain.eq_ignore_ascii_case(host))
}

fn open(row: &PrRow) -> bool {
    row.info.state == "OPEN"
}

/// How far from merging: the lower, the sooner it is shown.
fn readiness(row: &PrRow) -> u8 {
    let passing = row.checks == Some(ChecksState::Passing);
    if row.conflicting {
        4
    } else if !open(row) {
        3
    } else if row.info.is_draft || !passing {
        2
    } else {
        u8::from(row.review != Some(ReviewDecision::Approved))
    }
}

/// What holds back one of the reader's own: the lower, the more it waits for them.
fn author_priority(row: &PrRow) -> u8 {
    if !open(row) {
        6
    } else if row.conflicting {
        0
    } else if row.review == Some(ReviewDecision::ChangesRequested) {
        1
    } else if row.checks == Some(ChecksState::Failing) {
        2
    } else if row.info.is_draft {
        3
    } else if row.checks == Some(ChecksState::Passing)
        && row.review == Some(ReviewDecision::Approved)
    {
        5
    } else {
        4
    }
}

fn size(row: &PrRow) -> u64 {
    row.additions + row.deletions
}

/// Most recently updated first. Both hosts write RFC 3339 in UTC, which sorts as text.
fn recency(a: &PrRow, b: &PrRow) -> Ordering {
    b.updated_at.cmp(&a.updated_at)
}

/// Rows with a value come first, then by value.
fn known_first<T: Ord>(a: Option<T>, b: Option<T>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if descending => b.cmp(&a),
        (Some(a), Some(b)) => a.cmp(&b),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

fn order(a: &PrRow, b: &PrRow, sort: PrListSort, role: PrInvolvement) -> Ordering {
    let created = |row: &PrRow| Some(row.created_at.clone()).filter(|at| !at.is_empty());
    let measured = |row: &PrRow| Some(size(row)).filter(|size| *size > 0);
    match sort {
        PrListSort::Ready => readiness(a)
            .cmp(&readiness(b))
            .then_with(|| known_first(measured(a), measured(b), false)),
        PrListSort::Blocked => match role {
            PrInvolvement::Authored => author_priority(a).cmp(&author_priority(b)),
            PrInvolvement::Reviewing => open(b).cmp(&open(a)),
            // Not waiting on the reader: the order stays.
            PrInvolvement::All => return Ordering::Equal,
        },
        PrListSort::Updated => Ordering::Equal,
        PrListSort::Newest => known_first(created(a), created(b), true),
        PrListSort::Oldest => known_first(created(a), created(b), false),
        PrListSort::Largest => known_first(measured(a), measured(b), true),
        PrListSort::Smallest => known_first(measured(a), measured(b), false),
    }
    .then_with(|| recency(a, b))
}

/// The rows loaded before a search that hold what is typed and are not among `found`: a
/// host matches whole words, so it misses those a part of a word names. T3 Code adds them.
#[must_use]
pub fn partial_matches(found: &[PrEntry], loaded: &[PrEntry], query: &str) -> Vec<PrEntry> {
    loaded
        .iter()
        .filter(|entry| {
            says(entry, query)
                && !found
                    .iter()
                    .any(|other| other.is(&entry.repo, entry.row.info.number))
        })
        .cloned()
        .collect()
}

/// The rows of `entries` that pass `filter`, grouped and in its order. A row `searched`
/// refuses was not searched by its host for the words typed, so they narrow it here.
#[must_use]
pub fn group_prs(
    entries: &[PrEntry],
    filter: &PrListFilter,
    viewers: &Viewers,
    searched: &dyn Fn(&PrEntry) -> bool,
) -> Vec<PrGroup> {
    let shown: Vec<usize> = (0..entries.len())
        .filter(|&at| {
            passes(&entries[at], filter, viewers)
                && (searched(&entries[at]) || says(&entries[at], &filter.query))
        })
        .collect();
    let mut groups = match filter.involvement {
        PrInvolvement::All => {
            let mut buckets = [("Authored", Vec::new()), ("Review requested", Vec::new())];
            let mut others = Vec::new();
            for at in shown {
                if authored(&entries[at], viewers) {
                    buckets[0].1.push(at);
                } else if review_requested(&entries[at], viewers) {
                    buckets[1].1.push(at);
                } else {
                    others.push(at);
                }
            }
            buckets
                .into_iter()
                .chain([("Others", others)])
                .map(|(label, rows)| PrGroup { label, rows })
                .collect()
        }
        _ => vec![PrGroup {
            label: "",
            rows: shown,
        }],
    };
    groups.retain(|group| !group.rows.is_empty());
    // What a search found keeps the order it was found in under the two ranked sorts.
    let ranked = matches!(filter.sort, PrListSort::Ready | PrListSort::Blocked);
    for group in &mut groups {
        let role = match group.label {
            "Authored" => PrInvolvement::Authored,
            "Review requested" => PrInvolvement::Reviewing,
            _ => filter.involvement,
        };
        group.rows.sort_by(|&a, &b| {
            let (a, b) = (&entries[a].row, &entries[b].row);
            if ranked && !filter.query.is_empty() {
                Ordering::Equal
            } else {
                order(a, b, filter.sort, role)
            }
        });
    }
    groups
}

impl Engine {
    /// The folders the pages read: every project's own, then those linked to it, each once
    /// for each project that has it.
    ///
    /// # Errors
    /// When the projects cannot be read.
    pub fn page_sources(&self) -> Result<Vec<PageSource>> {
        let mut seen = HashSet::new();
        let mut sources = Vec::new();
        for project in self.projects()? {
            let linked = self.linked_repos(&project.id).unwrap_or_else(|error| {
                log::warn!("couldn't read the linked repositories: {error}");
                Vec::new()
            });
            let folders = std::iter::once(project.root_path.clone())
                .chain(linked.into_iter().map(|repo| repo.root_path));
            for folder in folders {
                let folder = PathBuf::from(folder);
                if seen.insert((project.id.clone(), folder.clone())) {
                    sources.push(PageSource {
                        project: project.id.clone(),
                        project_name: project.name.clone(),
                        folder,
                    });
                }
            }
        }
        Ok(sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_git::PullRequestInfo;

    fn entry(number: u64, author: &str, asked: &[&str]) -> PrEntry {
        PrEntry {
            source: PageSource {
                project: ProjectId::from("p".to_string()),
                project_name: "p".into(),
                folder: "/p".into(),
            },
            repo: RepoId {
                host: PrHost::GitHub,
                domain: "github.com".into(),
                path: "o/r".into(),
            },
            row: PrRow {
                info: PullRequestInfo {
                    host: PrHost::GitHub,
                    number,
                    ended_at: String::new(),
                    title: format!("Change {number}"),
                    url: format!("https://github.com/o/r/pull/{number}"),
                    state: "OPEN".into(),
                    is_draft: false,
                    head_branch: "topic".into(),
                    base_branch: "main".into(),
                    head_sha: String::new(),
                },
                author: author.into(),
                labels: Vec::new(),
                review: None,
                checks: None,
                conflicting: false,
                review_requests: asked.iter().map(ToString::to_string).collect(),
                created_at: format!("2026-01-0{number}T00:00:00Z"),
                updated_at: format!("2026-02-0{number}T00:00:00Z"),
                additions: 0,
                deletions: 0,
            },
        }
    }

    fn me() -> Viewers {
        Viewers::from([("github.com".to_string(), "me".to_string())])
    }

    fn numbers(entries: &[PrEntry], groups: &[PrGroup]) -> Vec<(&'static str, Vec<u64>)> {
        groups
            .iter()
            .map(|group| {
                let rows = group.rows.iter().map(|&at| entries[at].row.info.number);
                (group.label, rows.collect())
            })
            .collect()
    }

    #[test]
    fn rows_group_by_what_the_reader_has_to_do_with_them() {
        let entries = [
            entry(1, "you", &[]),
            entry(2, "me", &["me"]),
            entry(3, "you", &["ME"]),
        ];
        let mut filter = PrListFilter::default();
        let groups = group_prs(&entries, &filter, &me(), &|_| true);
        assert_eq!(
            numbers(&entries, &groups),
            [
                ("Authored", vec![2]),
                ("Review requested", vec![3]),
                ("Others", vec![1])
            ]
        );
        filter.involvement = PrInvolvement::Reviewing;
        let groups = group_prs(&entries, &filter, &me(), &|_| true);
        assert_eq!(numbers(&entries, &groups), [("", vec![3, 2])]);
    }

    #[test]
    fn the_readiest_to_merge_comes_first_and_a_date_sort_follows_the_date() {
        let mut entries = [entry(1, "a", &[]), entry(2, "a", &[]), entry(3, "a", &[])];
        entries[0].row.checks = Some(ChecksState::Passing);
        entries[2].row.checks = Some(ChecksState::Passing);
        entries[2].row.review = Some(ReviewDecision::Approved);
        entries[1].row.conflicting = true;
        let mut filter = PrListFilter::default();
        let groups = group_prs(&entries, &filter, &me(), &|_| true);
        assert_eq!(numbers(&entries, &groups), [("Others", vec![3, 1, 2])]);
        filter.sort = PrListSort::Oldest;
        let groups = group_prs(&entries, &filter, &me(), &|_| true);
        assert_eq!(numbers(&entries, &groups), [("Others", vec![1, 2, 3])]);
    }

    #[test]
    fn a_filter_gitlab_cannot_answer_is_left_out_for_it() {
        let mut entries = [entry(1, "a", &[]), entry(2, "a", &[])];
        entries[1].repo.host = PrHost::GitLab;
        entries[1].repo.domain = "gitlab.com".into();
        let filter = PrListFilter {
            review: Some(ReviewFilter::Approved),
            ..PrListFilter::default()
        };
        let groups = group_prs(&entries, &filter, &me(), &|_| true);
        assert_eq!(numbers(&entries, &groups), [("Others", vec![2])]);
    }

    #[test]
    fn a_part_of_a_word_adds_loaded_rows_the_host_did_not_find() {
        let loaded = [
            entry(1, "ana", &[]),
            entry(2, "ana", &[]),
            entry(30, "ana", &[]),
        ];
        let found = [loaded[0].clone()];
        let added = partial_matches(&found, &loaded, "chang");
        let numbers: Vec<u64> = added.iter().map(|entry| entry.row.info.number).collect();
        assert_eq!(numbers, [2, 30]);
        assert!(partial_matches(&found, &loaded, "other").is_empty());
    }

    #[test]
    fn a_folder_two_projects_have_is_a_source_of_each() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["app", "api"] {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let done = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(done.success());
        }
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let app = engine.add_project(&tmp.path().join("app")).unwrap();
        engine.add_project(&tmp.path().join("api")).unwrap();
        engine.link_repo(&app.id, &tmp.path().join("api")).unwrap();
        let sources = engine.page_sources().unwrap();
        let api = sources
            .iter()
            .filter(|source| source.folder.ends_with("api"))
            .count();
        assert_eq!((sources.len(), api), (3, 2), "{sources:?}");
    }
}

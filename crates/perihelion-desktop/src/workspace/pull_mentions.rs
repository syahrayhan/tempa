//! `#` in the composer: the pull requests of the chat's repository, this chat's linked ones
//! first, read through `gh` or `glab` off the UI thread and kept for a little while.

use std::time::Instant;

use super::suggestions::{Pick, Suggestion, TriggerKind};
use super::*;
use perihelion_git::{ItemRef, PullRequestInfo, RepoId};

/// How long a list is good for before `#` reads it again.
const FRESH: Duration = Duration::from_secs(30);
/// The recent pull requests read, as in T3 Code.
const RECENT: usize = 99;
/// Typing this long ago, the host is asked for what the recent ones do not hold.
const SETTLED: Duration = Duration::from_millis(180);

/// A pull request the list offers, and what its chip and the agent are told.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct PullPick {
    pub(super) number: u64,
    pub(super) url: String,
    pub(super) title: String,
    /// `OPEN`, `MERGED` or `CLOSED`; empty for a linked one not read.
    pub(super) state: String,
    pub(super) draft: bool,
    pub(super) head: String,
    pub(super) base: String,
}

impl PullPick {
    pub(super) fn icon(&self) -> IconName {
        match self.state.as_str() {
            "CLOSED" => IconName::GitPullRequestClosed,
            "MERGED" => IconName::GitMerge,
            _ if self.draft => IconName::GitPullRequestDraft,
            _ => IconName::GitPullRequest,
        }
    }
}

impl From<&PullRequestInfo> for PullPick {
    fn from(pr: &PullRequestInfo) -> Self {
        Self {
            number: pr.number,
            url: pr.url.clone(),
            title: pr.title.clone(),
            state: pr.state.clone(),
            draft: pr.is_draft,
            head: pr.head_branch.clone(),
            base: pr.base_branch.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PullError {
    /// No repository on GitHub or GitLab, or no CLI for it.
    Unavailable,
    SignedOut,
    Failed,
}

fn pull_error(error: perihelion_git::Error) -> PullError {
    let said = error.to_string().to_lowercase();
    if said.contains("auth login") || said.contains("not logged") {
        PullError::SignedOut
    } else {
        PullError::Failed
    }
}

#[derive(Default)]
pub(super) struct PullMentions {
    /// The checkout the rest is about.
    pub(super) dir: PathBuf,
    pub(super) repo: Option<RepoId>,
    pub(super) list: Vec<PullPick>,
    pub(super) error: Option<PullError>,
    pub(super) read_at: Option<Instant>,
    pub(super) loading: bool,
    /// The query the host was last asked for, and the wait for its answer.
    asked: String,
    searching: bool,
    search_failed: bool,
    lookup: Option<gpui_kit::Task<()>>,
}

/// The repository of `dir` and its recent pull requests.
fn read(dir: &std::path::Path) -> Result<(RepoId, Vec<PullPick>), PullError> {
    let repo = perihelion_git::page_repo(dir)
        .map_err(pull_error)?
        .ok_or(PullError::Unavailable)?;
    let list =
        perihelion_git::search_prs(dir, &repo, "all", "", RECENT, true).map_err(pull_error)?;
    Ok((repo, list.iter().map(PullPick::from).collect()))
}

impl Workspace {
    pub(super) fn pulls_are_for_open(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.workdir == self.pulls.dir)
    }

    /// Reads the open checkout's pull requests, unless a fresh list is here or on its way.
    pub(super) fn load_pulls(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let dir = open.workdir.clone();
        if self.pulls.dir == dir {
            let fresh = self.pulls.read_at.is_some_and(|at| at.elapsed() < FRESH);
            if self.pulls.loading || fresh {
                return;
            }
        } else {
            // Another repository's list must not show meanwhile.
            self.pulls = PullMentions {
                dir: dir.clone(),
                ..PullMentions::default()
            };
        }
        self.pulls.loading = true;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn({
                    let dir = dir.clone();
                    async move { read(&dir) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.pulls.dir == dir {
                    this.pulls_read(read, cx);
                }
            });
        })
        .detach();
    }

    /// Takes what a read of the open checkout came back with.
    fn pulls_read(
        &mut self,
        read: Result<(RepoId, Vec<PullPick>), PullError>,
        cx: &mut Context<Self>,
    ) {
        match read {
            Ok((repo, list)) => {
                self.pulls.repo = Some(repo);
                self.pulls.list = list;
                self.pulls.error = None;
                self.pulls.asked.clear();
                self.pulls.loading = false;
                self.pulls.read_at = Some(Instant::now());
                // It may have asked another repository.
                self.pulls.lookup = None;
                self.pulls.searching = false;
                self.look_up_pulls(cx);
            }
            // The repository or the account may have changed: nothing read before stays,
            // and a running search goes with it.
            Err(error) => {
                self.pulls = PullMentions {
                    dir: std::mem::take(&mut self.pulls.dir),
                    error: Some(error),
                    read_at: Some(Instant::now()),
                    ..PullMentions::default()
                };
            }
        }
        cx.notify();
    }

    /// Asks the host for the typed number or words, for what is older than the recent ones.
    pub(super) fn look_up_pulls(&mut self, cx: &mut Context<Self>) {
        let Some(trigger) = self.suggestion_trigger(cx) else {
            return;
        };
        let query = trigger.query;
        let Some(repo) = self.pulls.repo.clone() else {
            return;
        };
        if trigger.kind != TriggerKind::Pull || query.is_empty() || self.pulls.asked == query {
            return;
        }
        self.pulls.asked = query.clone();
        self.pulls.searching = false;
        self.pulls.search_failed = false;
        // An older search must not answer for this one.
        self.pulls.lookup = None;
        let dir = self.pulls.dir.clone();
        let number = query
            .parse::<u64>()
            .ok()
            .filter(|number| !self.pulls.list.iter().any(|pr| pr.number == *number));
        if number.is_none() && query.chars().all(|c| c.is_ascii_digit()) {
            return;
        }
        self.pulls.searching = true;
        self.pulls.lookup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLED).await;
            let found = cx
                .background_spawn({
                    let dir = dir.clone();
                    async move {
                        match number {
                            Some(number) => perihelion_git::pr_of_number(&dir, &repo, number)
                                .map(|pr| pr.into_iter().collect()),
                            None => {
                                perihelion_git::search_prs(&dir, &repo, "all", &query, RECENT, true)
                            }
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.pulls.dir == dir {
                    this.pulls_found(found.map_err(pull_error), cx);
                }
            });
        }));
    }

    /// Takes the answer of a search for older pull requests.
    fn pulls_found(
        &mut self,
        found: Result<Vec<PullRequestInfo>, PullError>,
        cx: &mut Context<Self>,
    ) {
        self.pulls.searching = false;
        self.pulls.search_failed = found.is_err();
        for pr in &found.unwrap_or_default() {
            if !self
                .pulls
                .list
                .iter()
                .any(|known| known.number == pr.number)
            {
                self.pulls.list.push(pr.into());
            }
        }
        cx.notify();
    }

    /// The rows of the `#` list.
    pub(super) fn pull_rows(&self, query: &str) -> Vec<Suggestion> {
        let Some(open) = self.open.as_ref().filter(|_| self.pulls_are_for_open()) else {
            return Vec::new();
        };
        let Some(repo) = &self.pulls.repo else {
            return Vec::new();
        };
        let mut pulls = self.pulls.list.clone();
        let mut linked = HashSet::new();
        for item in self
            .engine
            .linked_items(&open.thread.id)
            .unwrap_or_default()
        {
            let here = ItemRef::parse(&item.url).is_some_and(|of| of.repo.same(repo));
            if item.issue || !here {
                continue;
            }
            linked.insert(item.number);
            if !pulls.iter().any(|pr| pr.number == item.number) {
                pulls.push(PullPick {
                    number: item.number,
                    url: item.url,
                    title: item.title,
                    state: String::new(),
                    draft: false,
                    head: String::new(),
                    base: String::new(),
                });
            }
        }
        let words: Vec<String> = pulls
            .iter()
            .map(|pr| format!("#{} {} {} {}", pr.number, pr.title, pr.head, pr.base))
            .collect();
        let candidates: Vec<(u64, &str, bool)> = pulls
            .iter()
            .zip(&words)
            .map(|(pr, words)| (pr.number, words.as_str(), linked.contains(&pr.number)))
            .collect();
        perihelion_engine::rank_pulls(query, &candidates)
            .into_iter()
            .map(|ix| Suggestion {
                label: format!("#{}", pulls[ix].number),
                description: pulls[ix].title.clone(),
                pick: Pick::Pull(pulls[ix].clone()),
            })
            .collect()
    }

    /// What the `#` list says when it has no rows.
    pub(super) fn no_pulls(&self, query: &str) -> SharedString {
        let pulls = &self.pulls;
        if pulls.loading || !self.pulls_are_for_open() {
            return "Finding pull request...".into();
        }
        match pulls.error {
            Some(PullError::Unavailable) => "Pull requests are not available for this project.",
            Some(PullError::SignedOut) => {
                "Sign in with `gh auth login` or `glab auth login` to read pull requests."
            }
            Some(PullError::Failed) => "Pull requests could not be read for this project.",
            None if query.is_empty() => "No pull requests found in this repository.",
            None if pulls.asked == query && pulls.searching => "Searching pull requests...",
            None if pulls.asked == query && pulls.search_failed => {
                "Pull requests could not be searched."
            }
            None => return format!("No pull request matches {query}.").into(),
        }
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    fn pull(number: u64, title: &str) -> PullPick {
        PullPick {
            number,
            url: format!("https://github.com/up/r/pull/{number}"),
            title: title.into(),
            state: "OPEN".into(),
            draft: false,
            head: "topic".into(),
            base: "main".into(),
        }
    }

    #[test]
    fn a_signed_out_cli_is_told_apart() {
        let failed = |said: &str| pull_error(perihelion_git::Error::InvalidInput(said.into()));
        assert_eq!(failed("run: gh auth login"), PullError::SignedOut);
        assert_eq!(failed("HTTP 502"), PullError::Failed);
    }

    #[gpui_kit::test]
    fn hash_lists_linked_pull_requests_first_and_picks_a_chip(cx: &mut TestAppContext) {
        let (view, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.composer.update(cx, |state, cx| state.focus(w, cx));
                view.pulls = PullMentions {
                    dir: view.open.as_ref().unwrap().workdir.clone(),
                    repo: ItemRef::parse("https://github.com/up/r/pull/1").map(|item| item.repo),
                    list: vec![pull(9, "Newest"), pull(3, "Older login fix")],
                    read_at: Some(Instant::now()),
                    ..PullMentions::default()
                };
                // Links are only taken for the repository `origin` names.
                for args in [
                    &["init", "-q"][..],
                    &["remote", "add", "origin", "https://github.com/up/r.git"],
                ] {
                    let status = std::process::Command::new("git")
                        .current_dir(&view.pulls.dir)
                        .args(args)
                        .status()
                        .unwrap();
                    assert!(status.success());
                }
                for (url, title) in [
                    ("https://github.com/up/r/pull/3", "Older login fix"),
                    ("https://github.com/up/r/pull/2", "Outside the list"),
                ] {
                    view.engine.link_item(&ids[0], url, title).unwrap();
                }
                let numbers: Vec<String> = view
                    .pull_rows("")
                    .into_iter()
                    .map(|row| row.label)
                    .collect();
                assert_eq!(numbers, ["#3", "#2", "#9"], "linked ones come first");
            });
            w.render_frame(app);
            w.input("see #login", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("pull-3").is_some());
            assert!(w.try_find("pull-9").is_none());
            w.press("enter", app);
            w.render_frame(app);
            assert!(w.try_find("pull-chip-0").is_some());
        })
        .unwrap();
        cx.update(|app| {
            let view = view.read(app);
            let draft = view.current_draft(app);
            assert_eq!(draft.text, "see ");
            let prompt = draft.prompt();
            assert!(
                prompt.contains("https://github.com/up/r/pull/3"),
                "{prompt}"
            );
            assert!(!prompt.contains("read_chat"), "{prompt}");
        });
    }

    #[gpui_kit::test]
    fn a_failed_read_drops_what_was_read_before(cx: &mut TestAppContext) {
        let (view, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.pulls.dir = view.open.as_ref().unwrap().workdir.clone();
                let repo = ItemRef::parse("https://github.com/up/r/pull/1")
                    .unwrap()
                    .repo;
                for (error, says) in [
                    (PullError::Unavailable, "not available"),
                    (PullError::SignedOut, "Sign in"),
                    (PullError::Failed, "could not be read"),
                ] {
                    view.pulls_read(Ok((repo.clone(), vec![pull(9, "Newest")])), cx);
                    assert_eq!(view.pull_rows("").len(), 1);
                    view.pulls_read(Err(error), cx);
                    assert!(view.pulls.repo.is_none() && view.pulls.list.is_empty());
                    assert!(view.pull_rows("").is_empty());
                    assert!(view.no_pulls("").contains(says), "{error:?}");
                }
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_older_number_is_searched_for_and_a_failure_is_told(cx: &mut TestAppContext) {
        let (view, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.composer.update(cx, |state, cx| state.focus(w, cx));
                view.pulls = PullMentions {
                    dir: view.open.as_ref().unwrap().workdir.clone(),
                    repo: ItemRef::parse("https://github.com/up/r/pull/1").map(|item| item.repo),
                    read_at: Some(Instant::now()),
                    ..PullMentions::default()
                };
            });
            w.render_frame(app);
            w.input("#999999", app);
        })
        .unwrap();
        cx.run_until_parked();
        // The clock has not moved, so the host has not been asked yet.
        cx.update(|app| {
            view.update(app, |view, cx| {
                assert_eq!(view.no_pulls("999999"), "Searching pull requests...");
                view.pulls_found(Err(PullError::Failed), cx);
                assert_eq!(
                    view.no_pulls("999999"),
                    "Pull requests could not be searched."
                );
                view.pulls_found(Ok(Vec::new()), cx);
                assert_eq!(view.no_pulls("999999"), "No pull request matches 999999.");
            });
        });
    }
}

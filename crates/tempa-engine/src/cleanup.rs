//! Storage cleanup: rules that remove worktrees, captures and rotated logs.
//! Every rule is off until the user turns it on.
//!
//! Whatever a rule says, a worktree goes only when Tempa made it, nothing is
//! using it, nothing in it is uncommitted and its commits are kept somewhere
//! else. Removal is never forced, and branches and chats are kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tempa_core::{Project, Thread, ThreadStatus, TimestampMs};

use crate::engine::{Engine, canonical, dir_size, worktree_dirs};
use crate::error::Result;
use crate::settings::{AppSettings, is_settled};

const DAY_MS: TimestampMs = 86_400_000;
/// A worktree made or used this recently may not have its chat's work yet.
const GRACE_MS: TimestampMs = 60 * 60 * 1000;
const REPORT_KEY: &str = "storage_cleanup_report";
/// Results kept for the report; the rest are only counted.
const REPORT_ENTRIES: usize = 200;

/// What besides uncommitted changes keeps a worktree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeepWhen {
    /// Ignored files too, except `node_modules`.
    AnyLocalFiles,
    /// Edits and untracked files.
    #[default]
    UncommittedChanges,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanupRules {
    pub worktree_on_delete: bool,
    pub worktree_on_merge: bool,
    pub worktree_after_days: Option<u32>,
    pub worktree_settled_after_days: Option<u32>,
    pub worktree_unchanged: bool,
    pub keep_when: KeepWhen,
    pub artifacts_after_days: Option<u32>,
    pub logs_after_days: Option<u32>,
}

impl CleanupRules {
    fn removes_worktrees(&self) -> bool {
        self.worktree_on_delete
            || self.worktree_on_merge
            || self.worktree_after_days.is_some()
            || self.worktree_settled_after_days.is_some()
            || self.worktree_unchanged
    }

    /// Whether any rule would remove anything.
    pub fn any(&self) -> bool {
        self.removes_worktrees()
            || self.artifacts_after_days.is_some()
            || self.logs_after_days.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupOutcome {
    Removed,
    Kept,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupEntry {
    /// A folder, or a file.
    pub path: PathBuf,
    pub thread_title: Option<String>,
    pub outcome: CleanupOutcome,
    pub reason: String,
    /// What removing it freed.
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupReport {
    pub finished_at: TimestampMs,
    pub removed: usize,
    pub kept: usize,
    pub failed: usize,
    pub bytes_freed: u64,
    pub entries: Vec<CleanupEntry>,
}

impl CleanupReport {
    fn add(&mut self, entry: CleanupEntry) {
        match entry.outcome {
            CleanupOutcome::Removed => {
                self.removed += 1;
                self.bytes_freed += entry.bytes;
            }
            CleanupOutcome::Kept => self.kept += 1,
            CleanupOutcome::Failed => self.failed += 1,
        }
        if self.entries.len() < REPORT_ENTRIES {
            self.entries.push(entry);
        }
    }
}

/// One of Tempa's worktrees with its linked repositories' ones beside it.
struct Group {
    dirs: Vec<PathBuf>,
}

/// Why one worktree of a group stays; `Ok` when it may go.
type Verdict = std::result::Result<(), String>;

impl Engine {
    /// The report of the last cleanup.
    pub fn last_cleanup(&self) -> Result<Option<CleanupReport>> {
        Ok(self
            .inner
            .store
            .get_setting(REPORT_KEY)?
            .and_then(|json| serde_json::from_str(&json).ok()))
    }

    /// Applies the cleanup rules at time `now`. `in_use` are folders an agent,
    /// a terminal or the screen holds. Blocking: it runs git.
    pub fn storage_cleanup(&self, in_use: &[PathBuf], now: TimestampMs) -> Result<CleanupReport> {
        let settings = self.settings()?;
        let mut report = CleanupReport::default();
        if settings.cleanup.removes_worktrees() {
            self.clean_worktrees(&settings, in_use, now, &mut report)?;
        }
        let data = self.data_dir();
        if let Some(days) = settings.cleanup.artifacts_after_days {
            old_files(&data.join("screenshots"), days, now, &mut report, |name| {
                name.ends_with(".png")
            });
        }
        if let Some(days) = settings.cleanup.logs_after_days {
            old_files(data, days, now, &mut report, |name| {
                name.ends_with(".log.1")
            });
        }
        report.finished_at = now;
        if let Ok(json) = serde_json::to_string(&report) {
            self.inner.store.set_setting(REPORT_KEY, &json)?;
        }
        Ok(report)
    }

    fn clean_worktrees(
        &self,
        settings: &AppSettings,
        in_use: &[PathBuf],
        now: TimestampMs,
        report: &mut CleanupReport,
    ) -> Result<()> {
        let projects = self.inner.store.list_projects()?;
        let mut threads: HashMap<PathBuf, Vec<Thread>> = HashMap::new();
        for project in &projects {
            for thread in self.inner.store.list_threads(&project.id)? {
                if let Some(path) = &thread.worktree_path {
                    threads
                        .entry(canonical(Path::new(path)))
                        .or_default()
                        .push(thread);
                }
            }
        }
        let owners = self.worktree_owners(&projects);
        let in_use: Vec<PathBuf> = in_use.iter().map(|path| canonical(path)).collect();
        for group in groups(worktree_dirs(&self.data_dir().join("worktrees"))) {
            let main = canonical(&group.dirs[0]);
            let using = threads.get(&main).map(Vec::as_slice).unwrap_or_default();
            let Some(rule) = self.rule_for(settings, &group.dirs[0], using, &owners, now) else {
                continue;
            };
            let title = using.first().map(|thread| thread.title.clone());
            let held = group.dirs.iter().any(|dir| {
                let dir = canonical(dir);
                in_use.iter().any(|path| path.starts_with(&dir))
            });
            let recent = now - modified(&group.dirs[0]) < GRACE_MS
                || using.iter().any(|t| now - t.updated_at < GRACE_MS);
            let verdict = if held {
                Err("An agent, a terminal or the open chat is using it.".to_owned())
            } else if using.iter().any(|t| {
                matches!(
                    t.status,
                    ThreadStatus::Running | ThreadStatus::NeedsApproval
                )
            }) {
                Err("Its chat is working.".to_owned())
            } else if recent {
                Err("It was used in the last hour.".to_owned())
            } else {
                group
                    .dirs
                    .iter()
                    .try_for_each(|dir| may_remove(dir, &owners, settings.cleanup.keep_when))
            };
            match verdict {
                Err(reason) => report.add(CleanupEntry {
                    path: group.dirs[0].clone(),
                    thread_title: title,
                    outcome: CleanupOutcome::Kept,
                    reason,
                    bytes: 0,
                }),
                // Linked repositories' worktrees first, the main one last.
                Ok(()) => {
                    for dir in group.dirs.iter().rev() {
                        report.add(remove(dir, &owners, rule, title.clone()));
                    }
                }
            }
        }
        Ok(())
    }

    /// Removes the worktrees no live (non-archived) chat uses, asked for by
    /// hand, and leftover empty folders. Returns how many were removed.
    pub fn prune_unused_worktrees(&self) -> Result<usize> {
        let projects = self.inner.store.list_projects()?;
        let mut live = Vec::new();
        for project in &projects {
            for thread in self.inner.store.list_threads(&project.id)? {
                if thread.status != ThreadStatus::Archived
                    && let Some(path) = thread.worktree_path
                {
                    live.push(canonical(Path::new(&path)));
                }
            }
        }
        let owners = self.worktree_owners(&projects);
        let mut removed = 0;
        for group in groups(worktree_dirs(&self.data_dir().join("worktrees"))) {
            if live.contains(&canonical(&group.dirs[0])) {
                continue;
            }
            if group
                .dirs
                .iter()
                .all(|dir| may_remove(dir, &owners, KeepWhen::UncommittedChanges).is_ok())
            {
                removed += group
                    .dirs
                    .iter()
                    .rev()
                    .filter(|dir| remove(dir, &owners, "", None).outcome == CleanupOutcome::Removed)
                    .count();
            } else {
                // Git does not know an empty leftover folder.
                removed += group
                    .dirs
                    .iter()
                    .filter(|dir| {
                        !owners.contains_key(&canonical(dir)) && std::fs::remove_dir(dir).is_ok()
                    })
                    .count();
            }
        }
        Ok(removed)
    }

    /// Every linked worktree of every project's repositories, by folder.
    fn worktree_owners(&self, projects: &[Project]) -> HashMap<PathBuf, PathBuf> {
        let mut roots: Vec<String> = Vec::new();
        for project in projects {
            roots.push(project.root_path.clone());
            roots.extend(
                self.linked_repos(&project.id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|repo| repo.root_path),
            );
        }
        let mut owners = HashMap::new();
        for root in roots {
            let Ok(repo) = tempa_git::Repo::discover(&root) else {
                continue;
            };
            for worktree in repo.list_worktrees().unwrap_or_default() {
                if !worktree.is_main {
                    owners.insert(canonical(&worktree.path), PathBuf::from(&root));
                }
            }
        }
        owners
    }

    /// The rule that asks for `dir` to go, if any does.
    fn rule_for(
        &self,
        settings: &AppSettings,
        dir: &Path,
        using: &[Thread],
        owners: &HashMap<PathBuf, PathBuf>,
        now: TimestampMs,
    ) -> Option<&'static str> {
        let rules = &settings.cleanup;
        if using.is_empty() && rules.worktree_on_delete {
            return Some("Its chat was deleted.");
        }
        let in_default = || {
            let root = owners.get(&canonical(dir))?;
            let branch = tempa_git::Repo::discover(root)
                .ok()?
                .default_branch()
                .ok()?;
            tempa_git::worktree_safety(dir, &branch)
                .ok()
                .map(|safety| safety.in_default)
        };
        if !using.is_empty() {
            let newest = using.iter().map(|t| t.updated_at).max().unwrap_or(now);
            if let Some(days) = rules.worktree_after_days
                && now - newest >= TimestampMs::from(days) * DAY_MS
            {
                return Some("Its chats have been inactive long enough.");
            }
            if let Some(days) = rules.worktree_settled_after_days
                && using.iter().all(|thread| {
                    settled_at(settings, thread, now)
                        .is_some_and(|at| now - at >= TimestampMs::from(days) * DAY_MS)
                })
            {
                return Some("Its chats have been settled long enough.");
            }
        }
        if rules.worktree_unchanged && in_default() == Some(true) {
            return Some("It adds no commit to the default branch.");
        }
        if rules.worktree_on_merge
            && in_default() == Some(true)
            && tempa_git::current_pr(dir)
                .ok()
                .flatten()
                .is_some_and(|pr| pr.state.eq_ignore_ascii_case("merged"))
        {
            return Some("Its pull request is merged.");
        }
        None
    }
}

/// When `thread` settled; `None` while it is active. Archived chats count.
fn settled_at(settings: &AppSettings, thread: &Thread, now: TimestampMs) -> Option<TimestampMs> {
    if thread.status == ThreadStatus::Archived {
        return Some(thread.updated_at);
    }
    let id = thread.id.as_str();
    let mark = settings.settle_marks.get(id).copied();
    let days = settings.auto_settle_days;
    if settings.keep_active.iter().any(|kept| kept == id) || !is_settled(thread, mark, days, now) {
        return None;
    }
    match mark.filter(|mark| mark.settled && mark.at >= thread.updated_at) {
        Some(mark) => Some(mark.at),
        None => Some(thread.updated_at + TimestampMs::from(days) * DAY_MS),
    }
}

/// Each chat's worktree with the `<name>+<repo>` ones beside it.
fn groups(mut dirs: Vec<PathBuf>) -> Vec<Group> {
    dirs.sort();
    let mains: Vec<PathBuf> = dirs.clone();
    let main_of = |dir: &PathBuf| {
        let leaf = dir.file_name()?.to_str()?;
        let (base, _) = leaf.split_once('+')?;
        Some(dir.with_file_name(base)).filter(|main| mains.contains(main))
    };
    let mut groups: Vec<Group> = Vec::new();
    for dir in dirs {
        let main = main_of(&dir);
        match groups
            .iter_mut()
            .find(|group| Some(&group.dirs[0]) == main.as_ref())
        {
            Some(group) => group.dirs.push(dir),
            None => groups.push(Group { dirs: vec![dir] }),
        }
    }
    groups
}

/// Whether removing `dir` loses nothing.
fn may_remove(dir: &Path, owners: &HashMap<PathBuf, PathBuf>, keep: KeepWhen) -> Verdict {
    let Some(root) = owners.get(&canonical(dir)) else {
        return Err("Git does not list it as a worktree Tempa made.".to_owned());
    };
    let safety = tempa_git::Repo::discover(root)
        .and_then(|repo| repo.default_branch())
        .and_then(|branch| tempa_git::worktree_safety(dir, &branch))
        .map_err(|error| format!("Couldn't check it: {error}"))?;
    if safety.uncommitted > 0 {
        return Err("It has uncommitted changes.".to_owned());
    }
    if !safety.commits_are_safe() {
        return Err("It has commits that are not pushed.".to_owned());
    }
    if keep == KeepWhen::AnyLocalFiles && safety.ignored {
        return Err("It has ignored files.".to_owned());
    }
    Ok(())
}

/// Removes a worktree [`may_remove`] passed, without forcing.
fn remove(
    dir: &Path,
    owners: &HashMap<PathBuf, PathBuf>,
    rule: &str,
    thread_title: Option<String>,
) -> CleanupEntry {
    let bytes = dir_size(dir);
    let removed = owners
        .get(&canonical(dir))
        .ok_or_else(|| "no repository lists it".to_owned())
        .and_then(|root| {
            tempa_git::Repo::discover(root)
                .and_then(|repo| repo.remove_worktree(dir, false))
                .map_err(|error| error.to_string())
        });
    let (outcome, reason, bytes) = match removed {
        Ok(()) => (CleanupOutcome::Removed, rule.to_owned(), bytes),
        Err(error) => (CleanupOutcome::Failed, error, 0),
    };
    CleanupEntry {
        path: dir.to_path_buf(),
        thread_title,
        outcome,
        reason,
        bytes,
    }
}

fn modified(path: &Path) -> TimestampMs {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |since: Duration| since.as_millis() as TimestampMs)
}

/// Deletes the files directly in `dir` that `matches` names and that were not
/// written to for `days`.
fn old_files(
    dir: &Path,
    days: u32,
    now: TimestampMs,
    report: &mut CleanupReport,
    matches: fn(&str) -> bool,
) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let wanted = entry.file_type().is_ok_and(|kind| kind.is_file())
            && matches(&entry.file_name().to_string_lossy())
            && now - modified(&path) >= TimestampMs::from(days) * DAY_MS;
        if !wanted {
            continue;
        }
        let bytes = entry.metadata().map_or(0, |meta| meta.len());
        let (outcome, reason, bytes) = match std::fs::remove_file(&path) {
            Ok(()) => (
                CleanupOutcome::Removed,
                format!("Older than {days} days."),
                bytes,
            ),
            Err(error) => (CleanupOutcome::Failed, error.to_string(), 0),
        };
        report.add(CleanupEntry {
            path,
            thread_title: None,
            outcome,
            reason,
            bytes,
        });
    }
}

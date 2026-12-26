//! Storage cleanup: rules that remove worktrees, captures and rotated logs.
//! Every rule is off until the user turns it on.
//!
//! Whatever a rule says, a worktree goes only when Perihelion made it, nothing is
//! using it, nothing in it is uncommitted and its commits are kept somewhere
//! else. Removal is never forced, and branches and chats are kept.
//!
//! A cleanup first plans, then looks at each worktree again right before it
//! removes it, while the caller holds a [`RemovalClaim`] on its folders: git
//! and `gh` take long enough for a chat or a terminal to start meanwhile.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use perihelion_core::{ProjectId, Thread, ThreadId, ThreadStatus, TimestampMs};
use perihelion_git::{PullRequestInfo, WorktreeSafety};
use serde::{Deserialize, Serialize};

use crate::engine::{Engine, canonical, dir_size};
use crate::error::{Error, Result};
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
    /// "Remove unused" ran this, not the rules.
    #[serde(default)]
    pub unused_only: bool,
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

/// One of Perihelion's worktrees with its linked repositories' ones beside it.
struct Group {
    dirs: Vec<PathBuf>,
}

/// Why one worktree of a group stays; `Ok` when it may go.
type Verdict = std::result::Result<(), String>;

/// How a cleanup asks a repository host about a worktree's pull request.
pub type PrOf<'a> =
    &'a dyn Fn(&Path) -> std::result::Result<Option<PullRequestInfo>, perihelion_git::Error>;

/// What asked for a cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupScope {
    /// The rules of Settings.
    Rules,
    /// "Remove unused", asked for by hand: every worktree no live chat uses.
    Unused,
}

/// A worktree the plan wants gone. It is checked again before it goes.
#[derive(Clone, Debug)]
pub struct CleanupCandidate {
    /// The chat's worktree with its linked repositories' ones.
    pub dirs: Vec<PathBuf>,
    scope: CleanupScope,
    /// `HEAD` of a merged pull request, which the host keeps.
    merged_head: Option<String>,
    /// What asked for it to go.
    pub rule: &'static str,
    pub thread_title: Option<String>,
}

impl CleanupCandidate {
    /// What removing it would free. Blocking: it walks the folders.
    pub fn bytes(&self) -> u64 {
        self.dirs.iter().map(|dir| dir_size(dir)).sum()
    }
}

/// The automatic worktree cleanup of one project, in place of the Settings one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectCleanup {
    Off,
    /// The worktree rules; captures and logs stay with Settings.
    Custom(CleanupRules),
}

#[derive(Debug)]
pub struct CleanupPlan {
    pub report: CleanupReport,
    pub candidates: Vec<CleanupCandidate>,
}

/// Commits of a worktree that are neither pushed nor in the default branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalCommits {
    /// This local branch keeps them when the worktree goes.
    OnBranch(String),
    /// A detached `HEAD` alone holds them: they go with the worktree.
    Lost { count: usize, head: String },
}

/// Who has which folder: a cleanup that removes it, or a step working in it.
/// One lock for both, so that neither starts under the other.
#[derive(Debug, Default)]
pub(crate) struct Folders {
    removing: HashSet<PathBuf>,
    used: HashMap<PathBuf, usize>,
}

impl Folders {
    fn used_below(&self, dir: &Path) -> bool {
        self.used.keys().any(|used| used.starts_with(dir))
    }
}

/// A folder something works in: no cleanup removes it until this is dropped.
#[derive(Debug)]
pub struct FolderUse {
    engine: Engine,
    dir: PathBuf,
}

impl Drop for FolderUse {
    fn drop(&mut self) {
        let mut folders = self.engine.folders();
        if let Some(count) = folders.used.get_mut(&self.dir) {
            *count -= 1;
            if *count == 0 {
                folders.used.remove(&self.dir);
            }
        }
    }
}

/// Holds folders while a cleanup removes them; see [`Engine::being_removed`].
#[derive(Debug)]
pub struct RemovalClaim {
    engine: Engine,
    dirs: Vec<PathBuf>,
}

impl Drop for RemovalClaim {
    fn drop(&mut self) {
        let mut folders = self.engine.folders();
        for dir in &self.dirs {
            folders.removing.remove(dir);
        }
    }
}

/// What the store and git say now about every worktree.
struct Facts {
    /// Chats by the worktree they work in.
    threads: HashMap<PathBuf, Vec<Thread>>,
    /// Every linked worktree of every repository, by folder.
    owners: HashMap<PathBuf, PathBuf>,
    /// Worktrees git has locked against removal.
    locked: HashSet<PathBuf>,
    /// Folders of projects and linked repositories.
    roots: Vec<PathBuf>,
    /// Chats a message from another agent waits for.
    messaged: HashSet<ThreadId>,
    /// Every root whose repository has a worktree: a project can be a subfolder
    /// of another one's repository.
    shared_by: HashMap<PathBuf, Vec<PathBuf>>,
    /// Roots whose repository git could not read.
    unread: Vec<PathBuf>,
    /// Which projects each repository belongs to, as their own or linked.
    project_roots: HashMap<PathBuf, Vec<ProjectId>>,
    /// Projects with their own cleanup.
    overrides: HashMap<ProjectId, ProjectCleanup>,
}

impl Facts {
    /// The worktree rules for `group`: its project's, else Settings'. A
    /// repository several projects share takes the strictest of theirs, where
    /// a project without its own has those of Settings.
    fn rules(&self, group: &Group, settings: &AppSettings) -> CleanupRules {
        let of_repositories = group
            .dirs
            .iter()
            .filter_map(|dir| self.shared_by.get(&canonical(dir)))
            .flatten();
        // One git could not read may be any project's.
        let of_repositories = of_repositories
            .chain(&self.unread)
            .filter_map(|root| self.project_roots.get(root))
            .flatten();
        let projects =
            (using(group, self).iter().map(|thread| &thread.project_id)).chain(of_repositories);
        let off = CleanupRules {
            keep_when: settings.cleanup.keep_when,
            ..CleanupRules::default()
        };
        let mut strictest: Option<CleanupRules> = None;
        for project in projects {
            let rules = match self.overrides.get(project) {
                None => &settings.cleanup,
                Some(ProjectCleanup::Custom(rules)) => rules,
                // "Remove unused" still asks what the others keep.
                Some(ProjectCleanup::Off) => &off,
            };
            strictest = Some(strictest.map_or(*rules, |other| other.stricter(rules)));
        }
        strictest.unwrap_or(settings.cleanup)
    }
}

impl CleanupRules {
    /// What removes a worktree only when both `self` and `other` would, and
    /// keeps what either keeps.
    fn stricter(self, other: &Self) -> Self {
        let longer = |a: Option<u32>, b: Option<u32>| a.zip(b).map(|(a, b)| a.max(b));
        Self {
            worktree_on_delete: self.worktree_on_delete && other.worktree_on_delete,
            worktree_on_merge: self.worktree_on_merge && other.worktree_on_merge,
            worktree_after_days: longer(self.worktree_after_days, other.worktree_after_days),
            worktree_settled_after_days: longer(
                self.worktree_settled_after_days,
                other.worktree_settled_after_days,
            ),
            worktree_unchanged: self.worktree_unchanged && other.worktree_unchanged,
            keep_when: match (self.keep_when, other.keep_when) {
                (KeepWhen::UncommittedChanges, KeepWhen::UncommittedChanges) => {
                    KeepWhen::UncommittedChanges
                }
                _ => KeepWhen::AnyLocalFiles,
            },
            // Old files are Settings' alone.
            ..self
        }
    }
}

/// What a rule or "Remove unused" wants done with one worktree.
struct Wanted {
    rule: &'static str,
    merged_head: Option<String>,
}

impl Engine {
    /// Whether any rule, of Settings or of a project, removes worktrees.
    fn cleans_worktrees(&self) -> Result<bool> {
        if self.settings()?.cleanup.removes_worktrees() {
            return Ok(true);
        }
        Ok(self.inner.store.list_projects()?.iter().any(|project| {
            matches!(
                self.project_defaults(&project.id).map(|d| d.cleanup),
                Ok(Some(ProjectCleanup::Custom(rules))) if rules.removes_worktrees()
            )
        }))
    }

    /// Whether a cleanup by the rules would do anything at all.
    pub fn cleanup_enabled(&self) -> bool {
        self.settings().is_ok_and(|s| s.cleanup.any()) || self.cleans_worktrees().unwrap_or(false)
    }

    /// The old captures and rotated logs the rules would delete now, and what
    /// they take.
    pub fn old_file_preview(
        &self,
        in_use: &[PathBuf],
        now: TimestampMs,
    ) -> Result<(Vec<PathBuf>, u64)> {
        let files: Vec<PathBuf> = self
            .expired_files(in_use, now)?
            .into_iter()
            .map(|(file, _)| file)
            .collect();
        let bytes = files
            .iter()
            .map(|file| std::fs::metadata(file).map_or(0, |meta| meta.len()))
            .sum();
        Ok((files, bytes))
    }

    /// The captures and rotated logs the rules delete, with the rule's days.
    fn expired_files(&self, in_use: &[PathBuf], now: TimestampMs) -> Result<Vec<(PathBuf, u32)>> {
        let settings = self.settings()?;
        let data = self.data_dir();
        let mut files = Vec::new();
        if let Some(days) = settings.cleanup.artifacts_after_days {
            let held = self.held_captures(in_use)?;
            let captures = old_files(&data.join("screenshots"), days, now, |name| {
                (name.ends_with(".png") || name.ends_with(".mp4"))
                    && !held.iter().any(|text| text.contains(name))
            });
            files.extend(captures.into_iter().map(|file| (file, days)));
        }
        if let Some(days) = settings.cleanup.logs_after_days {
            let logs = old_files(data, days, now, |name| name.ends_with(".log.1"));
            files.extend(logs.into_iter().map(|file| (file, days)));
        }
        Ok(files)
    }

    /// The report of the last cleanup.
    pub fn last_cleanup(&self) -> Result<Option<CleanupReport>> {
        Ok(self
            .inner
            .store
            .get_setting(REPORT_KEY)?
            .and_then(|json| serde_json::from_str(&json).ok()))
    }

    fn folders(&self) -> MutexGuard<'_, Folders> {
        self.inner
            .folders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `dirs` for a removal; `None` when one is already taken or a step
    /// works in one.
    pub fn claim_removal(&self, dirs: &[PathBuf]) -> Option<RemovalClaim> {
        let dirs: Vec<PathBuf> = dirs.iter().map(|dir| canonical(dir)).collect();
        let mut folders = self.folders();
        if dirs
            .iter()
            .any(|dir| folders.removing.contains(dir) || folders.used_below(dir))
        {
            return None;
        }
        folders.removing.extend(dirs.iter().cloned());
        drop(folders);
        Some(RemovalClaim {
            engine: self.clone(),
            dirs,
        })
    }

    /// Whether a cleanup is removing the folder `dir` is in. No agent or
    /// terminal may start there meanwhile.
    pub fn being_removed(&self, dir: &Path) -> bool {
        let folders = self.folders();
        !folders.removing.is_empty() && {
            let dir = canonical(dir);
            folders.removing.iter().any(|taken| dir.starts_with(taken))
        }
    }

    /// Holds `dir` for a step that works in it: a script, an agent or git. No
    /// cleanup removes it meanwhile. A terminal or a turn that stays is named
    /// in the cleanup's `in_use` instead, after asking [`Self::being_removed`].
    ///
    /// # Errors
    /// When a cleanup is removing it.
    pub fn use_folder(&self, dir: &Path) -> Result<FolderUse> {
        let dir = canonical(dir);
        let mut folders = self.folders();
        if folders.removing.iter().any(|taken| dir.starts_with(taken)) {
            return Err(Error::Invalid(
                "Perihelion is cleaning up this folder. Try again in a moment.".into(),
            ));
        }
        *folders.used.entry(dir.clone()).or_default() += 1;
        drop(folders);
        Ok(FolderUse {
            engine: self.clone(),
            dir,
        })
    }

    /// The folders something works in now.
    pub(crate) fn used_dirs(&self) -> Vec<PathBuf> {
        self.folders().used.keys().cloned().collect()
    }

    /// [`Self::use_folder`] for the folder `thread_id` works in.
    pub(crate) fn use_thread_folder(&self, thread_id: &ThreadId) -> Result<FolderUse> {
        self.use_folder(&self.workdir_of(thread_id)?)
    }

    /// Applies the cleanup rules at time `now`. `in_use` are folders and files
    /// an agent, a terminal, a draft or the screen holds. Blocking: it runs git.
    pub fn storage_cleanup(&self, in_use: &[PathBuf], now: TimestampMs) -> Result<CleanupReport> {
        self.cleanup_all(CleanupScope::Rules, in_use, now)
    }

    /// Removes the worktrees no live (non-archived) chat uses, asked for by
    /// hand, and leftover empty folders, with the guards of the rules.
    pub fn prune_unused_worktrees(
        &self,
        in_use: &[PathBuf],
        now: TimestampMs,
    ) -> Result<CleanupReport> {
        self.cleanup_all(CleanupScope::Unused, in_use, now)
    }

    fn cleanup_all(
        &self,
        scope: CleanupScope,
        in_use: &[PathBuf],
        now: TimestampMs,
    ) -> Result<CleanupReport> {
        let plan = self.plan_cleanup(scope, in_use, now, &perihelion_git::current_pr)?;
        let mut report = plan.report;
        for candidate in plan.candidates {
            match self.claim_removal(&candidate.dirs) {
                Some(_claim) => self.remove_candidate(&candidate, in_use, now, &mut report)?,
                None => self.keep_busy(&candidate, &mut report),
            }
        }
        self.finish_cleanup(report, in_use, None, now)
    }

    /// Decides what a cleanup would remove, and why it keeps the rest.
    /// Blocking: it runs git and `pr_of`.
    pub fn plan_cleanup(
        &self,
        scope: CleanupScope,
        in_use: &[PathBuf],
        now: TimestampMs,
        pr_of: PrOf<'_>,
    ) -> Result<CleanupPlan> {
        let settings = self.settings()?;
        let mut report = CleanupReport {
            unused_only: scope == CleanupScope::Unused,
            ..Default::default()
        };
        let mut candidates = Vec::new();
        if scope == CleanupScope::Unused || self.cleans_worktrees()? {
            let facts = self.cleanup_facts()?;
            let in_use: Vec<PathBuf> = in_use.iter().map(|path| canonical(path)).collect();
            for group in groups(self.made_worktrees()) {
                let merged_head = (scope == CleanupScope::Rules
                    && facts.rules(&group, &settings).worktree_on_merge)
                    .then(|| merged_head(&group.dirs[0], &facts, pr_of))
                    .flatten();
                let Some(wanted) = self.wanted(&settings, scope, &group, &facts, now, merged_head)
                else {
                    continue;
                };
                match self.guard(&settings, &group, &facts, &wanted, &in_use, now) {
                    Ok(()) => candidates.push(CleanupCandidate {
                        thread_title: title(&group, &facts),
                        rule: wanted.rule,
                        dirs: group.dirs,
                        scope,
                        merged_head: wanted.merged_head,
                    }),
                    Err(reason) => report.add(kept(&group, &facts, reason)),
                }
            }
        }
        Ok(CleanupPlan { report, candidates })
    }

    /// Removes `candidate` if it still may go: the chats, the settings and git
    /// are all read again. `in_use` is what is held right now, and the caller
    /// holds a [`RemovalClaim`] on the candidate's folders.
    pub fn remove_candidate(
        &self,
        candidate: &CleanupCandidate,
        in_use: &[PathBuf],
        now: TimestampMs,
        report: &mut CleanupReport,
    ) -> Result<()> {
        let settings = self.settings()?;
        let facts = self.cleanup_facts()?;
        let in_use: Vec<PathBuf> = in_use.iter().map(|path| canonical(path)).collect();
        let group = Group {
            dirs: candidate.dirs.clone(),
        };
        let merged_head = candidate.merged_head.clone();
        // Measured first: a walk between the last check and the removal would
        // leave that long for new work to appear.
        let sizes: Vec<u64> = group.dirs.iter().map(|dir| dir_size(dir)).collect();
        let Some(wanted) =
            self.wanted(&settings, candidate.scope, &group, &facts, now, merged_head)
        else {
            let reason = "It changed during the cleanup.".to_owned();
            report.add(kept(&group, &facts, reason));
            return Ok(());
        };
        if let Err(reason) = self.guard(&settings, &group, &facts, &wanted, &in_use, now) {
            report.add(kept(&group, &facts, reason));
            return Ok(());
        }
        // Again under the claim: the folder may have been swapped since.
        if !group.dirs.iter().all(|dir| self.is_made_worktree(dir)) {
            report.add(kept(
                &group,
                &facts,
                "It is not a worktree Perihelion made.".to_owned(),
            ));
            return Ok(());
        }
        self.remember_branch(&group, &facts);
        let title = title(&group, &facts);
        // The main worktree first, and nothing after a failure: with it gone,
        // the next message makes it and the linked ones again, while linked
        // ones gone from beside it would not come back.
        let main = group.dirs.first();
        let laid = match main.map(|main| self.run_layout_remove(main)) {
            Some(Err(error)) => {
                report.add(kept(&group, &facts, error.to_string()));
                return Ok(());
            }
            ran => matches!(ran, Some(Ok(true))),
        };
        let mut told = main.and_then(|main| self.take_worktree_warning(main));
        for (dir, bytes) in group.dirs.iter().zip(sizes) {
            // The project's own command may have taken it away already.
            let mut entry = if laid && dir.symlink_metadata().is_err() {
                CleanupEntry {
                    path: dir.clone(),
                    thread_title: title.clone(),
                    outcome: CleanupOutcome::Removed,
                    reason: wanted.rule.to_owned(),
                    bytes,
                }
            } else {
                remove(dir, bytes, &facts.owners, wanted.rule, title.clone())
            };
            if let Some(told) = told.take() {
                entry.reason = format!("{} {told}", entry.reason);
            }
            let failed = entry.outcome == CleanupOutcome::Failed;
            if let Some(root) = crate::layout::layout_root(dir) {
                // Only when empty.
                let _ = std::fs::remove_dir(root);
            }
            report.add(entry);
            if !failed {
                self.forget_worktree(dir);
            }
            // Saved as it goes: the cleanup may not get to its end.
            self.save_report(report, now);
            if failed {
                break;
            }
        }
        Ok(())
    }

    /// Records a candidate something else holds.
    pub fn keep_busy(&self, candidate: &CleanupCandidate, report: &mut CleanupReport) {
        report.add(CleanupEntry {
            path: candidate.dirs[0].clone(),
            thread_title: None,
            outcome: CleanupOutcome::Kept,
            reason: "Another step is running in it.".to_owned(),
            bytes: 0,
        });
    }

    /// Ends a cleanup: old captures and logs for the rules, then the report is
    /// saved. A capture that `in_use`, an unsent draft or a queued message
    /// holds stays. After a cleanup by hand, `shown` is what the user agreed
    /// to: a file that expired since then stays.
    pub fn finish_cleanup(
        &self,
        mut report: CleanupReport,
        in_use: &[PathBuf],
        shown: Option<&HashSet<PathBuf>>,
        now: TimestampMs,
    ) -> Result<CleanupReport> {
        if !report.unused_only {
            let agreed = |file: &PathBuf| shown.is_none_or(|shown| shown.contains(file));
            for (file, days) in self.expired_files(in_use, now)? {
                if !agreed(&file) {
                    continue;
                }
                delete_old_file(file, days, &mut report);
            }
        }
        self.save_report(&mut report, now);
        Ok(report)
    }

    /// Stores `report` as the last cleanup's. A failure does not stop the
    /// cleanup.
    fn save_report(&self, report: &mut CleanupReport, now: TimestampMs) {
        report.finished_at = now;
        let saved = serde_json::to_string(report)
            .map_err(|error| error.to_string())
            .and_then(|json| {
                self.inner
                    .store
                    .set_setting(REPORT_KEY, &json)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = saved {
            log::warn!("couldn't save the cleanup report: {error}");
        }
    }

    /// Texts that may name a capture still to be sent.
    fn held_captures(&self, in_use: &[PathBuf]) -> Result<Vec<String>> {
        let store = &self.inner.store;
        let mut held: Vec<String> = in_use
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        held.extend(
            store
                .settings_with_prefix("composer_draft:")?
                .into_iter()
                .map(|(_, draft)| draft),
        );
        held.extend(
            store
                .settings_with_prefix("prompt_stash:")?
                .into_iter()
                .map(|(_, stashed)| stashed),
        );
        held.extend(self.pending_agent_requests()?.into_iter().map(|r| r.text));
        Ok(held)
    }

    fn cleanup_facts(&self) -> Result<Facts> {
        let projects = self.inner.store.list_projects()?;
        let mut project_roots = HashMap::new();
        let mut overrides = HashMap::new();
        for project in &projects {
            let mut belongs = |root: &str| {
                let projects: &mut Vec<ProjectId> =
                    project_roots.entry(PathBuf::from(root)).or_default();
                projects.push(project.id.clone());
            };
            belongs(&project.root_path);
            for repo in self.linked_repos(&project.id)? {
                belongs(&repo.root_path);
            }
            // Unreadable defaults say nothing is known about its rules: keep.
            let unknown = ProjectCleanup::Custom(CleanupRules {
                keep_when: KeepWhen::AnyLocalFiles,
                ..CleanupRules::default()
            });
            if let Some(own) = self
                .project_defaults(&project.id)
                .map_or(Some(unknown), |d| d.cleanup)
            {
                overrides.insert(project.id.clone(), own);
            }
        }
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
        let mut roots: Vec<String> = Vec::new();
        for project in &projects {
            roots.push(project.root_path.clone());
            roots.extend(
                self.linked_repos(&project.id)?
                    .into_iter()
                    .map(|repo| repo.root_path),
            );
        }
        let messaged = self
            .pending_agent_requests()?
            .into_iter()
            .map(|request| request.thread_id)
            .collect();
        let Worktrees {
            owners,
            locked,
            shared_by,
            unread,
        } = worktrees_of(&roots);
        Ok(Facts {
            owners,
            locked,
            shared_by,
            unread,
            roots: roots
                .iter()
                .map(|root| canonical(Path::new(root)))
                .collect(),
            threads,
            messaged,
            project_roots,
            overrides,
        })
    }

    /// What asks for `group` to go, if anything does.
    fn wanted(
        &self,
        settings: &AppSettings,
        scope: CleanupScope,
        group: &Group,
        facts: &Facts,
        now: TimestampMs,
        merged_head: Option<String>,
    ) -> Option<Wanted> {
        let using = using(group, facts);
        let rules = facts.rules(group, settings);
        let wanted = |rule| {
            Some(Wanted {
                rule,
                merged_head: merged_head.clone(),
            })
        };
        if scope == CleanupScope::Unused {
            return using
                .iter()
                .all(|thread| thread.status == ThreadStatus::Archived)
                .then(|| wanted("No chat uses it."))
                .flatten();
        }
        if merged_head.is_some() && rules.worktree_on_merge {
            return wanted("Its pull request is merged.");
        }
        if using.is_empty() {
            if rules.worktree_on_delete {
                return wanted("Its chat was deleted.");
            }
            return None;
        }
        let newest = using.iter().map(|t| t.updated_at).max().unwrap_or(now);
        if let Some(days) = rules.worktree_after_days
            && now - newest >= TimestampMs::from(days) * DAY_MS
        {
            return wanted("Its chats have been inactive long enough.");
        }
        if let Some(days) = rules.worktree_settled_after_days
            && using.iter().all(|thread| {
                settled_at(self, settings, thread, now)
                    .is_some_and(|at| now - at >= TimestampMs::from(days) * DAY_MS)
            })
        {
            return wanted("Its chats have been settled long enough.");
        }
        // A worktree has no commit of its own before the first one, so only
        // finished chats qualify.
        if rules.worktree_unchanged
            && using
                .iter()
                .all(|thread| settled_at(self, settings, thread, now).is_some())
            && safety(&group.dirs[0], &facts.owners).is_ok_and(|safety| safety.in_default)
        {
            return wanted("It adds no commit to the default branch.");
        }
        None
    }

    /// Everything that keeps a worktree whatever asked for it to go.
    fn guard(
        &self,
        settings: &AppSettings,
        group: &Group,
        facts: &Facts,
        wanted: &Wanted,
        in_use: &[PathBuf],
        now: TimestampMs,
    ) -> Verdict {
        let using = using(group, facts);
        let dirs: Vec<PathBuf> = group.dirs.iter().map(|dir| canonical(dir)).collect();
        if dirs
            .iter()
            .any(|dir| in_use.iter().any(|path| path.starts_with(dir)))
        {
            return Err("An agent, a terminal or the open chat is using it.".to_owned());
        }
        if dirs.iter().any(|dir| self.folders().used_below(dir)) {
            return Err("Another step is running in it.".to_owned());
        }
        if dirs.iter().any(|dir| {
            facts
                .roots
                .iter()
                .any(|root| dir.starts_with(root) || root.starts_with(dir))
        }) {
            return Err("It holds, or lies in, a project's folder.".to_owned());
        }
        // Before anything of the group goes: a lock found halfway would leave
        // the chat without some of its folders.
        if dirs.iter().any(|dir| facts.locked.contains(dir)) {
            return Err("Git has it locked.".to_owned());
        }
        if using.iter().any(|t| {
            matches!(
                t.status,
                ThreadStatus::Running | ThreadStatus::NeedsApproval
            )
        }) {
            return Err("Its chat is working.".to_owned());
        }
        for thread in using {
            if self.shipping(&thread.id).map_err(|e| e.to_string())? {
                return Err("Its chat is being shipped.".to_owned());
            }
            if facts.messaged.contains(&thread.id) {
                return Err("A message waits for its chat.".to_owned());
            }
        }
        if now - modified(&group.dirs[0]) < GRACE_MS
            || using.iter().any(|t| now - t.updated_at < GRACE_MS)
        {
            return Err("It was used in the last hour.".to_owned());
        }
        // Before a checkout goes: what holds the folder keeps all of it.
        if let Some(held) = self.layout_held(&group.dirs[0]) {
            return Err(held.to_string());
        }
        if is_leftover(group, &facts.owners) {
            return Ok(());
        }
        // The merged head counts for the chat's own repository only.
        group.dirs.iter().enumerate().try_for_each(|(ix, dir)| {
            let merged_head = wanted.merged_head.as_deref().filter(|_| ix == 0);
            let keep = facts.rules(group, settings).keep_when;
            may_remove(dir, &facts.owners, keep, merged_head)
        })
    }

    /// Stores the branch each chat's worktree is on, so that the next message
    /// makes it again from there.
    fn remember_branch(&self, group: &Group, facts: &Facts) {
        let Ok(Some(branch)) =
            perihelion_git::Repo::discover(&group.dirs[0]).and_then(|repo| repo.current_branch())
        else {
            return;
        };
        for thread in using(group, facts) {
            if thread.branch.as_deref() == Some(branch.as_str()) {
                continue;
            }
            // The branch alone: the chat may have been renamed or archived
            // since it was read.
            if let Err(error) = self.inner.store.set_thread_branch(&thread.id, &branch) {
                log::warn!("couldn't store the branch of {}: {error}", thread.id);
            }
        }
    }

    /// What becomes of the commits of `thread_id`'s worktree that are neither
    /// pushed nor in the default branch, if it goes. Blocking: runs git.
    pub fn local_only_commits(&self, thread_id: &ThreadId) -> Result<Option<LocalCommits>> {
        let thread = self.thread_of(thread_id)?;
        let Some(dir) = thread.worktree_path.as_deref().map(Path::new) else {
            return Ok(None);
        };
        if !dir.is_dir() {
            return Ok(None);
        }
        let repo = perihelion_git::Repo::discover(dir)?;
        let project = self.project_of(&thread.project_id)?;
        let default = perihelion_git::Repo::discover(&project.root_path)?.default_branch()?;
        let safety = perihelion_git::worktree_safety(dir, &default)?;
        if safety.commits_are_safe() {
            return Ok(None);
        }
        if let Some(branch) = repo.current_branch()? {
            return Ok(Some(LocalCommits::OnBranch(branch)));
        }
        // Detached: the chat's stored branch says nothing about these commits.
        let count = perihelion_git::unreferenced_commits(dir)?;
        if count > 0 {
            let head = safety.head.chars().take(7).collect();
            return Ok(Some(LocalCommits::Lost { count, head }));
        }
        Ok(perihelion_git::branch_holding_head(dir)?.map(LocalCommits::OnBranch))
    }

    /// Whether the next message can make `thread_id`'s missing worktree again.
    /// Cheap enough for the UI thread.
    pub fn restorable_worktree(&self, thread_id: &ThreadId) -> bool {
        self.missing_worktree(thread_id).is_ok_and(|m| m.is_some())
    }

    /// A chat's own worktree that Perihelion made and that is gone.
    fn missing_worktree(&self, thread_id: &ThreadId) -> Result<Option<(Thread, PathBuf, String)>> {
        let thread = self.thread_of(thread_id)?;
        let (Some(path), Some(branch)) = (&thread.worktree_path, thread.branch.clone()) else {
            return Ok(None);
        };
        let path = PathBuf::from(path);
        let root = self.data_dir().join("worktrees");
        let ours = path.starts_with(&root)
            || self.is_recorded_worktree(&path)
            || path
                .parent()
                .is_some_and(|parent| canonical(parent).starts_with(canonical(&root)));
        Ok((ours && !path.exists()).then_some((thread, path, branch)))
    }

    /// Makes the worktree a cleanup took again, from the chat's branch.
    /// Does nothing when it is there. Blocking: it runs git.
    ///
    /// # Errors
    /// When the branch is gone or checked out elsewhere.
    pub fn restore_worktree(&self, thread_id: &ThreadId) -> Result<()> {
        let Some((thread, path, branch)) = self.missing_worktree(thread_id)? else {
            return Ok(());
        };
        let project = self.project_of(&thread.project_id)?;
        let repo = perihelion_git::Repo::discover(&project.root_path)?;
        if !perihelion_git::list_branches(repo.root())?
            .iter()
            .any(|b| !b.is_remote && b.name == branch)
        {
            return Err(Error::Invalid(format!(
                "Perihelion can't make this chat's worktree again: the branch {branch} is gone."
            )));
        }
        for worktree in repo.list_worktrees()? {
            if canonical(&worktree.path) == canonical(&path) {
                // Still on git's list although the folder is gone.
                repo.remove_worktree(&worktree.path, false)?;
            } else if worktree.branch.as_deref() == Some(branch.as_str()) {
                return Err(Error::Invalid(format!(
                    "Perihelion can't make this chat's worktree again: {branch} is checked out in {}. \
                     Switch that folder to another branch, then send again.",
                    worktree.path.display()
                )));
            }
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::io(format!("creating {}", parent.display()), e))?;
        }
        if crate::layout::layout_root(&path).is_some() && self.project_layout(&project).is_some() {
            self.lay_out(&project, thread_id, (&path, &branch), None)?;
            self.prepare_new_worktree(Path::new(&project.root_path), &path);
            return Ok(());
        }
        self.make_worktree(&repo, &path, &branch, None)?;
        self.prepare_new_worktree(Path::new(&project.root_path), &path);
        self.create_linked_worktrees(&project, thread_id, &path, &branch);
        self.init_worktree_submodules(&project.id, &path);
        Ok(())
    }
}

fn using<'a>(group: &Group, facts: &'a Facts) -> &'a [Thread] {
    facts
        .threads
        .get(&canonical(&group.dirs[0]))
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn title(group: &Group, facts: &Facts) -> Option<String> {
    using(group, facts).first().map(|t| t.title.clone())
}

fn kept(group: &Group, facts: &Facts, reason: String) -> CleanupEntry {
    CleanupEntry {
        path: group.dirs[0].clone(),
        thread_title: title(group, facts),
        outcome: CleanupOutcome::Kept,
        reason,
        bytes: 0,
    }
}

/// The linked worktrees of the repositories of some folders.
#[derive(Default)]
struct Worktrees {
    owners: HashMap<PathBuf, PathBuf>,
    locked: HashSet<PathBuf>,
    shared_by: HashMap<PathBuf, Vec<PathBuf>>,
    unread: Vec<PathBuf>,
}

fn worktrees_of(roots: &[String]) -> Worktrees {
    let mut found = Worktrees::default();
    let mut lists = Vec::new();
    let mut lost = Vec::new();
    for root in roots {
        let root = PathBuf::from(root);
        // A branch without the folder may be checked out: its repository is
        // that of the nearest folder that is there.
        let Some(near) = root.ancestors().find(|folder| folder.is_dir()) else {
            continue;
        };
        if near != root {
            lost.push(root.clone());
        }
        let listed = match perihelion_git::Repo::discover(near) {
            Err(perihelion_git::Error::NotARepository(_)) => {
                lost.push(root);
                continue;
            }
            repo => repo.and_then(|repo| repo.list_worktrees()),
        };
        let worktrees = match listed {
            Ok(worktrees) => worktrees,
            Err(error) => {
                log::warn!("couldn't list the worktrees of a project: {error}");
                found.unread.push(root);
                continue;
            }
        };
        for worktree in &worktrees {
            if !worktree.is_main {
                let path = canonical(&worktree.path);
                if worktree.locked {
                    found.locked.insert(path.clone());
                }
                let shared = found.shared_by.entry(path.clone()).or_default();
                shared.push(root.clone());
                found.owners.insert(path, near.to_owned());
            }
        }
        lists.push(worktrees);
    }
    // A project can be a worktree itself, on a disk that isn't there now and may
    // leave an empty folder. Git lists it until it is pruned, perhaps in another
    // case than the disk has.
    let plain = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    for root in &lost {
        for worktrees in &lists {
            if (worktrees.iter()).any(|one| plain(root).starts_with(plain(&one.path))) {
                for linked in worktrees.iter().filter(|one| !one.is_main) {
                    let shared = found.shared_by.entry(canonical(&linked.path));
                    shared.or_default().push(root.clone());
                }
            }
        }
    }
    found
}

/// Empty folders git does not know, which a cleanup by hand takes away.
fn is_leftover(group: &Group, owners: &HashMap<PathBuf, PathBuf>) -> bool {
    group.dirs.iter().all(|dir| {
        !owners.contains_key(&canonical(dir))
            && std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
    })
}

/// `HEAD` of the worktree at `dir` when its pull request into the default
/// branch is merged and ends at that commit, or the default branch has it.
fn merged_head(dir: &Path, facts: &Facts, pr_of: PrOf<'_>) -> Option<String> {
    let safety = safety(dir, &facts.owners).ok()?;
    let pr = pr_of(dir)
        .ok()
        .flatten()
        .filter(|pr| pr.state.eq_ignore_ascii_case("merged"))?;
    let root = facts.owners.get(&canonical(dir))?;
    let default = perihelion_git::Repo::discover(root)
        .ok()?
        .default_branch()
        .ok()?;
    let same_commit = pr.base_branch == default && pr.head_sha == safety.head;
    (safety.in_default || same_commit).then_some(safety.head)
}

fn safety(
    dir: &Path,
    owners: &HashMap<PathBuf, PathBuf>,
) -> std::result::Result<WorktreeSafety, String> {
    let Some(root) = owners.get(&canonical(dir)) else {
        return Err("Git does not list it as a worktree Perihelion made.".to_owned());
    };
    perihelion_git::Repo::discover(root)
        .and_then(|repo| repo.default_branch())
        .and_then(|branch| perihelion_git::worktree_safety(dir, &branch))
        .map_err(|error| format!("Couldn't check it: {error}"))
}

/// When `thread` settled; `None` while it is active. Archived chats count.
fn settled_at(
    engine: &Engine,
    settings: &AppSettings,
    thread: &Thread,
    now: TimestampMs,
) -> Option<TimestampMs> {
    if thread.status == ThreadStatus::Archived {
        return Some(thread.updated_at);
    }
    let id = thread.id.as_str();
    let mark = settings.settle_marks.get(id).copied();
    let days = engine.quiet_days(settings, &thread.id);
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
fn may_remove(
    dir: &Path,
    owners: &HashMap<PathBuf, PathBuf>,
    keep: KeepWhen,
    merged_head: Option<&str>,
) -> Verdict {
    git_allows(dir, owners, keep, merged_head)?;
    // Whatever `keep` says: what another repository holds is nowhere else.
    match perihelion_git::held_below(dir) {
        Ok(None) => {}
        Ok(Some(reason)) => return Err(reason.to_owned()),
        Err(error) => return Err(format!("Couldn't check it: {error}")),
    }
    // Again after the walk, which can take long.
    git_allows(dir, owners, keep, merged_head)
}

/// The part of [`may_remove`] that git answers.
fn git_allows(
    dir: &Path,
    owners: &HashMap<PathBuf, PathBuf>,
    keep: KeepWhen,
    merged_head: Option<&str>,
) -> Verdict {
    let safety = safety(dir, owners)?;
    if let Some(reason) = safety.local_work() {
        return Err(reason.to_owned());
    }
    if !safety.commits_are_safe() && merged_head != Some(safety.head.as_str()) {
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
    bytes: u64,
    owners: &HashMap<PathBuf, PathBuf>,
    rule: &str,
    thread_title: Option<String>,
) -> CleanupEntry {
    let removed = match owners.get(&canonical(dir)) {
        // Only an empty folder goes this way.
        None => std::fs::remove_dir(dir).map_err(|error| error.to_string()),
        Some(root) => perihelion_git::Repo::discover(root)
            .and_then(|repo| repo.remove_worktree(dir, false))
            .map_err(|error| error.to_string()),
    };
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

fn delete_old_file(path: PathBuf, days: u32, report: &mut CleanupReport) {
    let bytes = std::fs::metadata(&path).map_or(0, |meta| meta.len());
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

/// The files directly in `dir` that `matches` names and that were not written
/// to for `days`.
fn old_files(
    dir: &Path,
    days: u32,
    now: TimestampMs,
    matches: impl Fn(&str) -> bool,
) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && matches(&entry.file_name().to_string_lossy())
                && now - modified(&entry.path()) >= TimestampMs::from(days) * DAY_MS
        })
        .map(|entry| entry.path())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Isolation;

    #[test]
    fn storing_the_branch_leaves_what_changed_meanwhile() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine
            .create_demo_project(&tmp.path().join("demo"))
            .unwrap();
        let thread = engine
            .create_thread(&project.id, "Before", Isolation::Worktree)
            .unwrap();
        let dir = PathBuf::from(thread.worktree_path.clone().unwrap());
        engine.create_branch(&thread.id, "moved", None).unwrap();
        engine.checkout_branch(&thread.id, "moved").unwrap();
        let mut stored = engine.thread_of(&thread.id).unwrap();
        stored.branch = thread.branch.clone();
        engine.store().update_thread(&stored).unwrap();

        let facts = engine.cleanup_facts().unwrap();
        // Renamed while git looked at the worktree.
        engine.rename_thread(&thread.id, "After").unwrap();
        engine.remember_branch(&Group { dirs: vec![dir] }, &facts);

        let now = engine.thread_of(&thread.id).unwrap();
        assert_eq!(
            (now.title.as_str(), now.branch.as_deref()),
            ("After", Some("moved"))
        );
    }
}

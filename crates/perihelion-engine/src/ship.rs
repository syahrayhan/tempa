//! Ship it: one action that takes a worktree chat from "the agent is done"
//! to "merged". Perihelion commits what the agent left, pushes the branch, opens a
//! pull request, sends failing CI back to the agent (at most
//! [`MAX_SHIP_FIXES`] times) and new review comments from the repository's
//! team (at most [`MAX_FEEDBACK_ROUNDS`] times), merges the base branch in
//! and sends its conflicts to the agent when the pull request conflicts (at
//! most [`MAX_CONFLICT_ROUNDS`] times), marks a draft ready, and
//! squash-merges once the checks pass and no review blocks it. GitHub only,
//! through `gh`.
//!
//! The engine decides and does the git and `gh` work; the UI calls
//! [`Engine::ship_step`] on an idle chat every few seconds, starts a turn for
//! a [`ShipStep::Fix`], then calls [`Engine::record_ship_fix_sent`].

use std::path::Path;

use perihelion_core::{Thread, ThreadId, TimestampMs, now_ms};
use perihelion_git::{CiStatus, CiVerdict, MergeMethod, PrAction, PrCheck, PrHost, RepoId};
use serde::{Deserialize, Serialize};

use crate::ci_fix::{build_fix, failure_signature};
use crate::conflicts::{BaseUpdate, merge_base};
use crate::engine::{Engine, is_git_repo};
use crate::error::{Error, Result};
use crate::watch::conflict_event;

/// How many CI fixes go to the agent before shipping stops and asks the user.
pub const MAX_SHIP_FIXES: u32 = 3;

/// How many rounds of review comments go to the agent before shipping stops.
pub const MAX_FEEDBACK_ROUNDS: u32 = 5;

/// How many times merge conflicts go to the agent before shipping stops.
pub const MAX_CONFLICT_ROUNDS: u32 = 3;

/// How long after a push "no checks reported" still means "checks haven't
/// started yet" rather than "this repository has no CI".
const CHECKS_GRACE_MS: TimestampMs = 120_000;

/// Commit subjects listed in the body of a pull request Ship it opens.
const BODY_COMMITS: usize = 30;

fn ship_key(thread_id: &ThreadId) -> String {
    format!("ship:{thread_id}")
}

/// What is stored per chat under [`ship_key`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ShipRecord {
    active: bool,
    #[serde(default)]
    pr_number: Option<u64>,
    /// CI fixes sent since shipping started.
    #[serde(default)]
    fixes: u32,
    /// Signature of the CI round the last fix was for.
    #[serde(default)]
    last_fix: Option<String>,
    /// Rounds of review comments sent since shipping started.
    #[serde(default)]
    feedback_rounds: u32,
    /// Times merge conflicts went to the agent since shipping started.
    #[serde(default)]
    conflict_rounds: u32,
    /// What a watch claims for the conflict last found, so that none tells it again.
    #[serde(default)]
    conflict: Option<String>,
    /// When Perihelion last pushed the branch.
    #[serde(default)]
    pushed_at: TimestampMs,
    /// The latest thing shipping did or waits for, for the UI.
    #[serde(default)]
    note: String,
}

/// Whether a [`ShipStep::Waiting`] note waits on checks, which end by
/// themselves, rather than on a person.
pub fn waits_on_checks(note: &str) -> bool {
    note.starts_with("Waiting for checks")
}

/// Where shipping a chat stands, for the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShipState {
    /// Whether Perihelion is still working on it.
    pub active: bool,
    /// The pull request, once there is one.
    pub pr_number: Option<u64>,
    /// The latest step or wait, or why it stopped.
    pub note: String,
}

/// What one look at a shipping chat did or found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShipStep {
    /// The chat isn't being shipped.
    Off,
    /// Perihelion did something (committed, pushed, opened or readied the PR).
    Progress(String),
    /// Nothing to do until something changes (checks running, a review).
    Waiting(String),
    /// Send this to the chat's agent, then call
    /// [`Engine::record_ship_fix_sent`] with the signature.
    Fix {
        pr_number: u64,
        signature: String,
        prompt: String,
    },
    /// Send this review feedback to the chat's agent, then call
    /// [`Engine::record_ship_feedback_sent`] with the ids.
    Feedback {
        pr_number: u64,
        ids: Vec<String>,
        prompt: String,
    },
    /// Merging the base branch in conflicted: send this to the chat's agent,
    /// then call [`Engine::record_ship_conflicts_sent`].
    Conflicts { pr_number: u64, prompt: String },
    /// The pull request merged; shipping is over.
    Merged { pr_number: u64, url: String },
    /// Shipping stopped and needs the user; the text says why.
    Stopped(String),
}

/// What the pull request looks like, for [`decide`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct PrFacts {
    state: String,
    is_draft: bool,
    mergeable: String,
    review_decision: String,
    verdict: CiVerdict,
    head_sha: String,
    /// Whether the team left review feedback the agent hasn't seen.
    new_feedback: bool,
}

impl PrFacts {
    fn of(status: &CiStatus, new_feedback: bool) -> Self {
        Self {
            state: status.pr.state.clone(),
            is_draft: status.pr.is_draft,
            mergeable: status.mergeable.clone(),
            review_decision: status.review_decision.clone(),
            verdict: perihelion_git::ci_verdict(&status.checks),
            head_sha: status.head_sha.clone(),
            new_feedback,
        }
    }
}

/// What to do with an open pull request. Pure, for testing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Decision {
    Merged,
    Stop(String),
    Wait(String),
    MarkReady,
    Fix {
        signature: String,
        failed: Vec<PrCheck>,
    },
    Feedback,
    /// Merge the base branch in; conflicts go to the agent.
    Conflicts,
    Merge,
}

fn check_names(failed: &[PrCheck]) -> String {
    failed
        .iter()
        .map(|c| c.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn decide(record: &ShipRecord, facts: &PrFacts, number: u64, now: TimestampMs) -> Decision {
    match facts.state.as_str() {
        "MERGED" => return Decision::Merged,
        "CLOSED" => {
            return Decision::Stop(format!("PR #{number} was closed without merging."));
        }
        _ => {}
    }
    if facts.is_draft {
        return Decision::MarkReady;
    }
    if facts.mergeable == "CONFLICTING" {
        if record.conflict_rounds >= MAX_CONFLICT_ROUNDS {
            return Decision::Stop(format!(
                "PR #{number} still conflicts with its base branch after {MAX_CONFLICT_ROUNDS} \
                 tries. Resolve the conflicts, then ship again."
            ));
        }
        return Decision::Conflicts;
    }
    match &facts.verdict {
        CiVerdict::Failing(failed) => {
            let signature = failure_signature(&facts.head_sha, failed);
            if record.last_fix.as_deref() == Some(signature.as_str()) {
                return Decision::Stop(format!(
                    "Checks still fail after the agent's fix ({}). Look at PR #{number}.",
                    check_names(failed)
                ));
            }
            if record.fixes >= MAX_SHIP_FIXES {
                return Decision::Stop(format!(
                    "Checks still fail after {MAX_SHIP_FIXES} fixes ({}). Look at PR #{number}.",
                    check_names(failed)
                ));
            }
            return Decision::Fix {
                signature,
                failed: failed.clone(),
            };
        }
        CiVerdict::Pending | CiVerdict::NoChecks | CiVerdict::Passing => {}
    }
    if facts.new_feedback {
        if record.feedback_rounds >= MAX_FEEDBACK_ROUNDS {
            return Decision::Stop(format!(
                "Reviewers are still commenting after {MAX_FEEDBACK_ROUNDS} rounds. Look at PR #{number}."
            ));
        }
        return Decision::Feedback;
    }
    match &facts.verdict {
        CiVerdict::Pending => return Decision::Wait("Waiting for checks to finish.".to_owned()),
        CiVerdict::NoChecks if now.saturating_sub(record.pushed_at) < CHECKS_GRACE_MS => {
            return Decision::Wait("Waiting for checks to start.".to_owned());
        }
        _ => {}
    }
    if facts.mergeable == "UNKNOWN" {
        return Decision::Wait("Waiting for GitHub to check that the PR can merge.".to_owned());
    }
    match facts.review_decision.as_str() {
        "CHANGES_REQUESTED" if record.feedback_rounds > 0 => Decision::Wait(format!(
            "The agent worked on the requested changes. PR #{number} is waiting for the reviewer."
        )),
        "CHANGES_REQUESTED" => {
            Decision::Stop(format!("A reviewer asked for changes on PR #{number}."))
        }
        "REVIEW_REQUIRED" => Decision::Wait(format!(
            "Checks pass. PR #{number} is waiting for an approving review."
        )),
        _ => Decision::Merge,
    }
}

/// The commit message for work the agent left uncommitted.
fn commit_message(title: &str, has_pr: bool) -> String {
    if has_pr {
        format!("Address feedback: {title}")
    } else {
        title.to_owned()
    }
}

/// The body of the pull request Ship it opens: its commits, newest last.
pub(crate) fn pr_body(subjects: &[String]) -> String {
    let mut body = String::from("Opened by Perihelion's Ship it.\n");
    if !subjects.is_empty() {
        body.push_str("\nCommits:\n");
        for subject in subjects {
            body.push_str("- ");
            body.push_str(subject);
            body.push('\n');
        }
    }
    body
}

impl Engine {
    fn ship_record(&self, thread_id: &ThreadId) -> Result<ShipRecord> {
        Ok(self
            .inner
            .store
            .get_setting(&ship_key(thread_id))?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default())
    }

    fn save_ship_record(&self, thread_id: &ThreadId, record: &ShipRecord) -> Result<()> {
        let json = serde_json::to_string(record)
            .map_err(|e| Error::Invalid(format!("couldn't save the ship state: {e}")))?;
        self.inner.store.set_setting(&ship_key(thread_id), &json)?;
        Ok(())
    }

    /// Where shipping `thread_id` stands; `None` when it was never shipped.
    pub fn ship_state(&self, thread_id: &ThreadId) -> Result<Option<ShipState>> {
        let Some(json) = self.inner.store.get_setting(&ship_key(thread_id))? else {
            return Ok(None);
        };
        let record: ShipRecord = serde_json::from_str(&json).unwrap_or_default();
        Ok(Some(ShipState {
            active: record.active,
            pr_number: record.pr_number,
            note: record.note,
        }))
    }

    /// Whether Perihelion is shipping `thread_id` right now.
    pub fn shipping(&self, thread_id: &ThreadId) -> Result<bool> {
        Ok(self.ship_record(thread_id)?.active)
    }

    /// Starts shipping `thread_id`. Only chats with a worktree of their own
    /// can ship, so the branch has one owner. Starting again after a stop
    /// begins a fresh count of fixes.
    pub fn start_ship(&self, thread_id: &ThreadId) -> Result<()> {
        let thread = self.thread_of(thread_id)?;
        if thread.worktree_path.is_none() {
            return Err(Error::Invalid(
                "Ship it needs a chat with its own worktree, so only one chat owns the branch"
                    .to_owned(),
            ));
        }
        let previous = self.ship_record(thread_id)?;
        let record = ShipRecord {
            active: true,
            pr_number: previous.pr_number,
            note: "Starting.".to_owned(),
            ..ShipRecord::default()
        };
        self.save_ship_record(thread_id, &record)
    }

    /// Stops shipping `thread_id`; the pull request stays as it is.
    pub fn stop_ship(&self, thread_id: &ThreadId) -> Result<()> {
        let mut record = self.ship_record(thread_id)?;
        if !record.active {
            return Ok(());
        }
        record.active = false;
        record.note = "Stopped.".to_owned();
        self.save_ship_record(thread_id, &record)
    }

    /// Remembers that the fix for CI round `signature` went to the agent.
    pub fn record_ship_fix_sent(&self, thread_id: &ThreadId, signature: &str) -> Result<()> {
        let mut record = self.ship_record(thread_id)?;
        if record.last_fix.as_deref() == Some(signature) {
            return Ok(());
        }
        record.last_fix = Some(signature.to_owned());
        record.fixes = record.fixes.saturating_add(1);
        record.note = "The agent is fixing the failing checks.".to_owned();
        // Neither a watch nor auto-fix sends this round again once shipping stops.
        self.claim_event(&format!("checks:{signature}"));
        self.save_ship_record(thread_id, &record)
    }

    /// Remembers that merge conflicts went to the agent.
    pub fn record_ship_conflicts_sent(&self, thread_id: &ThreadId) -> Result<()> {
        let mut record = self.ship_record(thread_id)?;
        record.conflict_rounds = record.conflict_rounds.saturating_add(1);
        record.note = "The agent is resolving merge conflicts with the base branch.".to_owned();
        self.mark_conflict_told(thread_id);
        // Also for a watch added after this, such as the one the agent asks for now.
        if let Some(event) = &record.conflict {
            self.claim_event(event);
        }
        self.save_ship_record(thread_id, &record)
    }

    /// Remembers that review feedback `ids` went to the agent.
    pub fn record_ship_feedback_sent(&self, thread_id: &ThreadId, ids: &[String]) -> Result<()> {
        self.record_feedback_sent(thread_id, ids)?;
        let mut record = self.ship_record(thread_id)?;
        record.feedback_rounds = record.feedback_rounds.saturating_add(1);
        record.note = "The agent is working on the review comments.".to_owned();
        self.save_ship_record(thread_id, &record)
    }

    /// Takes the next step of shipping `thread_id`. Blocking (runs `git` and
    /// `gh`); call it off the UI thread, and only while no turn runs on the
    /// chat, so Perihelion never commits half of the agent's work.
    pub fn ship_step(&self, thread_id: &ThreadId) -> Result<ShipStep> {
        let _use = self.use_thread_folder(thread_id)?;
        let mut record = self.ship_record(thread_id)?;
        if !record.active {
            return Ok(ShipStep::Off);
        }
        let step = match self.ship_step_inner(thread_id, &mut record) {
            Ok(step) => step,
            // Offline or `gh` signed out: keep shipping, try again later.
            Err(error) => ShipStep::Waiting(format!("Couldn't reach GitHub: {error}")),
        };
        match &step {
            ShipStep::Merged { pr_number, .. } => {
                record.active = false;
                record.note = format!("Merged PR #{pr_number}.");
            }
            ShipStep::Stopped(why) => {
                record.active = false;
                record.note = why.clone();
            }
            ShipStep::Progress(note) | ShipStep::Waiting(note) => record.note = note.clone(),
            ShipStep::Fix { .. }
            | ShipStep::Feedback { .. }
            | ShipStep::Conflicts { .. }
            | ShipStep::Off => {}
        }
        self.save_ship_record(thread_id, &record)?;
        Ok(step)
    }

    fn ship_step_inner(&self, thread_id: &ThreadId, record: &mut ShipRecord) -> Result<ShipStep> {
        let thread = self.thread_of(thread_id)?;
        if thread.worktree_path.is_none() {
            return Ok(ShipStep::Stopped(
                "Ship it needs a chat with its own worktree.".to_owned(),
            ));
        }
        let dir = self.workdir(&thread)?;
        if !dir.exists() || !is_git_repo(&dir) {
            return Ok(ShipStep::Stopped("The chat's worktree is gone.".to_owned()));
        }
        if perihelion_git::detect_pr_host(&dir) != PrHost::GitHub {
            return Ok(ShipStep::Stopped(
                "Ship it works with GitHub remotes, through the gh CLI.".to_owned(),
            ));
        }
        let branch = perihelion_git::Repo::discover(&dir)?.current_branch()?;
        let Some(branch) = branch else {
            return Ok(ShipStep::Stopped(
                "The worktree isn't on a branch (detached HEAD).".to_owned(),
            ));
        };
        if perihelion_git::is_protected_branch(&branch) {
            return Ok(ShipStep::Stopped(format!(
                "The worktree is on {branch}. Ship it only ships feature branches."
            )));
        }

        let mut done = Vec::new();
        if perihelion_git::merge_in_progress(&dir)? {
            // The agent was given conflicts; finish the merge it resolved.
            match perihelion_git::finish_merge(&dir) {
                Ok(_) => done.push("finished merging the base branch".to_owned()),
                Err(perihelion_git::Error::InvalidInput(why)) => {
                    return Ok(ShipStep::Stopped(format!(
                        "The merge with the base branch isn't resolved: {why}. Resolve it, \
                         then ship again."
                    )));
                }
                Err(error) => {
                    return Ok(ShipStep::Stopped(format!(
                        "Couldn't finish the merge: {error}"
                    )));
                }
            }
        }
        if !perihelion_git::status(&dir)?.is_empty() {
            let fallback = commit_message(thread.title.trim(), record.pr_number.is_some());
            let message = self.commit_message_or(thread_id, &dir, &fallback);
            // Writing it can take a minute.
            if perihelion_git::Repo::discover(&dir)?
                .current_branch()?
                .as_ref()
                != Some(&branch)
            {
                return Ok(ShipStep::Stopped(format!(
                    "The worktree left {branch} before the commit. Switch back, then ship again."
                )));
            }
            match perihelion_git::commit_all(&dir, &message) {
                Ok(_) => done.push("committed the agent's changes".to_owned()),
                Err(perihelion_git::Error::NothingToCommit) => {}
                Err(error) => {
                    return Ok(ShipStep::Stopped(format!("Couldn't commit: {error}")));
                }
            }
        }
        let ahead = perihelion_git::commits_ahead_of_upstream(&dir)?;
        if ahead != Some(0) {
            if let Err(error) = perihelion_git::push_branch(&dir) {
                return Ok(ShipStep::Stopped(format!(
                    "Couldn't push {branch}: {error}"
                )));
            }
            record.pushed_at = now_ms();
            done.push(format!("pushed {branch}"));
        }

        let Some(status) = perihelion_git::ci_status(&dir)? else {
            return self.open_ship_pr(&thread, &dir, &branch, record, done);
        };
        let number = status.pr.number;
        record.pr_number = Some(number);
        if !done.is_empty() && status.pr.state == "OPEN" {
            // A new push starts a new CI round; look at it next time.
            return Ok(ShipStep::Progress(format!(
                "{} on PR #{number}. Waiting for checks.",
                capitalize(&done.join(" and "))
            )));
        }
        let feedback = if status.pr.state == "OPEN" {
            let items = perihelion_git::pr_feedback(&dir, number)?;
            self.unsent_feedback(thread_id, &status.pr, &items, true)?
        } else {
            None
        };
        let facts = PrFacts::of(&status, feedback.is_some());
        match decide(record, &facts, number, now_ms()) {
            Decision::Merged => Ok(ShipStep::Merged {
                pr_number: number,
                url: status.pr.url,
            }),
            Decision::Stop(why) => Ok(ShipStep::Stopped(why)),
            Decision::Wait(why) => Ok(ShipStep::Waiting(why)),
            Decision::MarkReady => match change_pr(&dir, &status, &PrAction::Ready, false) {
                Ok(()) => Ok(ShipStep::Progress(format!(
                    "Marked PR #{number} ready for review."
                ))),
                Err(error) => Ok(ShipStep::Stopped(format!(
                    "Couldn't mark PR #{number} ready: {error}"
                ))),
            },
            Decision::Fix { signature, failed } => {
                let fix = build_fix(&dir, &status, &failed, signature);
                Ok(ShipStep::Fix {
                    pr_number: number,
                    signature: fix.signature,
                    prompt: fix.prompt,
                })
            }
            Decision::Feedback => match feedback {
                Some(batch) => Ok(ShipStep::Feedback {
                    pr_number: number,
                    ids: batch.ids,
                    prompt: batch.prompt,
                }),
                None => Ok(ShipStep::Waiting("Looking at review comments.".to_owned())),
            },
            Decision::Conflicts => {
                let base = status.pr.base_branch.clone();
                match merge_base(&dir, &base, &branch) {
                    Ok(BaseUpdate::Conflicts { prompt, .. }) => {
                        record.conflict = Some(conflict_event(&status.pr.url, &status.head_sha));
                        Ok(ShipStep::Conflicts {
                            pr_number: number,
                            prompt,
                        })
                    }
                    Ok(BaseUpdate::Merged { .. }) => match perihelion_git::push_branch(&dir) {
                        Ok(_) => {
                            record.pushed_at = now_ms();
                            Ok(ShipStep::Progress(format!(
                                "Merged {base} into {branch} without conflicts and pushed. \
                                 Waiting for checks."
                            )))
                        }
                        Err(error) => Ok(ShipStep::Stopped(format!(
                            "Couldn't push {branch}: {error}"
                        ))),
                    },
                    Ok(BaseUpdate::UpToDate { .. }) => Ok(ShipStep::Waiting(format!(
                        "{branch} already has {base}; waiting for GitHub to see it."
                    ))),
                    Err(error) => Ok(ShipStep::Stopped(format!(
                        "Couldn't merge {base} into {branch}: {error}"
                    ))),
                }
            }
            // Pinned to the head whose checks and reviews were just looked at.
            Decision::Merge => match change_pr(
                &dir,
                &status,
                &PrAction::Merge {
                    method: MergeMethod::Squash,
                    head: status.head_sha.clone(),
                },
                self.settings()?.remove_agent_credits_on_merge,
            ) {
                Ok(()) => Ok(ShipStep::Merged {
                    pr_number: number,
                    url: status.pr.url,
                }),
                Err(error) => Ok(ShipStep::Stopped(format!(
                    "Couldn't merge PR #{number}: {error}"
                ))),
            },
        }
    }

    /// Opens the pull request for a pushed branch that has none yet.
    fn open_ship_pr(
        &self,
        thread: &Thread,
        dir: &Path,
        branch: &str,
        record: &mut ShipRecord,
        done: Vec<String>,
    ) -> Result<ShipStep> {
        let base = perihelion_git::branch_base(dir)?;
        let subjects = match &base {
            Some(base) => perihelion_git::commit_subjects_since(dir, base, BODY_COMMITS)?,
            None => Vec::new(),
        };
        if subjects.is_empty() {
            return Ok(ShipStep::Stopped(
                "Nothing to ship yet: the branch has no commits of its own.".to_owned(),
            ));
        }
        let title = match thread.title.trim() {
            "" => subjects.last().cloned().unwrap_or_default(),
            title => title.to_owned(),
        };
        let (title, body) = self.pull_request_or(&thread.id, dir, &title, &pr_body(&subjects));
        // Pushing and writing the text can take minutes.
        if perihelion_git::Repo::discover(dir)?
            .current_branch()?
            .as_deref()
            != Some(branch)
        {
            return Ok(ShipStep::Stopped(format!(
                "The worktree left {branch} before the pull request was opened. Switch back, then ship again."
            )));
        }
        let url = match perihelion_git::create_pr(dir, &title, &body, false) {
            Ok(url) => url,
            Err(error) => {
                return Ok(ShipStep::Stopped(format!(
                    "Couldn't open the pull request: {error}"
                )));
            }
        };
        record.pr_number = perihelion_git::pr_number_from_url(&url);
        record.pushed_at = now_ms();
        let opened = match record.pr_number {
            Some(number) => format!("opened PR #{number}"),
            None => format!("opened {url}"),
        };
        let mut done = done;
        done.push(opened);
        Ok(ShipStep::Progress(format!(
            "{}. Waiting for checks.",
            capitalize(&done.join(", "))
        )))
    }
}

/// Runs `action` on the pull request `status` describes.
fn change_pr(
    dir: &Path,
    status: &CiStatus,
    action: &PrAction,
    remove_agent_credits: bool,
) -> perihelion_git::Result<()> {
    let repository = RepoId::from_pr_url(&status.pr.url).ok_or_else(|| {
        perihelion_git::Error::Parse(format!("unexpected pull request url: {}", status.pr.url))
    })?;
    perihelion_git::run_pr_change_with(
        dir,
        &repository,
        status.pr.number,
        action,
        remove_agent_credits,
    )
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(verdict: CiVerdict) -> PrFacts {
        PrFacts {
            state: "OPEN".into(),
            is_draft: false,
            mergeable: "MERGEABLE".into(),
            review_decision: String::new(),
            verdict,
            head_sha: "abc".into(),
            new_feedback: false,
        }
    }

    fn failing(name: &str) -> CiVerdict {
        CiVerdict::Failing(vec![PrCheck {
            name: name.into(),
            state: "FAILURE".into(),
            link: None,
        }])
    }

    fn active() -> ShipRecord {
        ShipRecord {
            active: true,
            pushed_at: 1_000,
            ..ShipRecord::default()
        }
    }

    #[test]
    fn passing_checks_merge_and_finished_prs_end() {
        let record = active();
        assert_eq!(
            decide(&record, &facts(CiVerdict::Passing), 7, 10_000),
            Decision::Merge
        );
        let merged = PrFacts {
            state: "MERGED".into(),
            ..facts(CiVerdict::Passing)
        };
        assert_eq!(decide(&record, &merged, 7, 10_000), Decision::Merged);
        let closed = PrFacts {
            state: "CLOSED".into(),
            ..facts(CiVerdict::Passing)
        };
        assert!(matches!(decide(&record, &closed, 7, 0), Decision::Stop(_)));
    }

    #[test]
    fn waits_for_checks_and_for_reviews() {
        let record = active();
        assert!(matches!(
            decide(&record, &facts(CiVerdict::Pending), 7, 10_000),
            Decision::Wait(_)
        ));
        // Right after a push no checks may be reported yet.
        assert!(matches!(
            decide(&record, &facts(CiVerdict::NoChecks), 7, 2_000),
            Decision::Wait(_)
        ));
        // Long after, a repository without CI merges.
        assert_eq!(
            decide(
                &record,
                &facts(CiVerdict::NoChecks),
                7,
                1_000 + CHECKS_GRACE_MS
            ),
            Decision::Merge
        );
        let review = PrFacts {
            review_decision: "REVIEW_REQUIRED".into(),
            ..facts(CiVerdict::Passing)
        };
        assert!(matches!(
            decide(&record, &review, 7, 10_000),
            Decision::Wait(_)
        ));
        let changes = PrFacts {
            review_decision: "CHANGES_REQUESTED".into(),
            ..facts(CiVerdict::Passing)
        };
        assert!(matches!(
            decide(&record, &changes, 7, 10_000),
            Decision::Stop(_)
        ));
        let unknown = PrFacts {
            mergeable: "UNKNOWN".into(),
            ..facts(CiVerdict::Passing)
        };
        assert!(matches!(
            decide(&record, &unknown, 7, 10_000),
            Decision::Wait(_)
        ));
    }

    #[test]
    fn drafts_are_readied_and_conflicts_go_to_the_agent() {
        let mut record = active();
        let draft = PrFacts {
            is_draft: true,
            ..facts(CiVerdict::Passing)
        };
        assert_eq!(decide(&record, &draft, 7, 10_000), Decision::MarkReady);
        let conflicting = PrFacts {
            mergeable: "CONFLICTING".into(),
            ..facts(CiVerdict::Pending)
        };
        assert_eq!(
            decide(&record, &conflicting, 7, 10_000),
            Decision::Conflicts
        );
        record.conflict_rounds = MAX_CONFLICT_ROUNDS;
        match decide(&record, &conflicting, 7, 10_000) {
            Decision::Stop(why) => assert!(why.contains("conflicts"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn failing_checks_go_to_the_agent_once_per_round_and_at_most_three_times() {
        let mut record = active();
        let round = facts(failing("test"));
        let Decision::Fix { signature, failed } = decide(&record, &round, 7, 10_000) else {
            panic!("expected a fix");
        };
        assert_eq!(signature, "abc:test");
        assert_eq!(failed.len(), 1);

        // The same round after the fix went out means the fix didn't help.
        record.last_fix = Some(signature);
        record.fixes = 1;
        assert!(matches!(
            decide(&record, &round, 7, 10_000),
            Decision::Stop(_)
        ));
        // A new push is a new round.
        let next = PrFacts {
            head_sha: "def".into(),
            ..round.clone()
        };
        assert!(matches!(
            decide(&record, &next, 7, 10_000),
            Decision::Fix { .. }
        ));
        record.fixes = MAX_SHIP_FIXES;
        match decide(&record, &next, 7, 10_000) {
            Decision::Stop(why) => assert!(why.contains("3 fixes"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn review_feedback_goes_to_the_agent_before_merging() {
        let mut record = active();
        let commented = PrFacts {
            new_feedback: true,
            ..facts(CiVerdict::Pending)
        };
        assert_eq!(decide(&record, &commented, 7, 10_000), Decision::Feedback);
        // Failing checks come first.
        let both = PrFacts {
            new_feedback: true,
            ..facts(failing("test"))
        };
        assert!(matches!(
            decide(&record, &both, 7, 10_000),
            Decision::Fix { .. }
        ));
        // After the agent worked on requested changes, Perihelion waits for the reviewer.
        let changes = PrFacts {
            review_decision: "CHANGES_REQUESTED".into(),
            ..facts(CiVerdict::Passing)
        };
        record.feedback_rounds = 1;
        assert!(matches!(
            decide(&record, &changes, 7, 10_000),
            Decision::Wait(_)
        ));
        record.feedback_rounds = MAX_FEEDBACK_ROUNDS;
        assert!(matches!(
            decide(&record, &commented, 7, 10_000),
            Decision::Stop(_)
        ));
    }

    #[test]
    fn bodies_and_messages() {
        let body = pr_body(&["one".into(), "two".into()]);
        assert!(body.contains("- one\n- two\n"));
        assert!(!pr_body(&[]).contains("Commits"));
        assert_eq!(commit_message("Add x", false), "Add x");
        assert_eq!(commit_message("Add x", true), "Address feedback: Add x");
        assert_eq!(capitalize("pushed x"), "Pushed x");
    }
}

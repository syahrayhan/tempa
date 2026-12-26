//! What the diff compares: the choices of its scope menu, and reading one from Git.

use perihelion_engine::DiffViewScope;

use super::*;
use crate::change_tree::tree_order;

/// What the file list and the diffs compare.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DiffScope {
    /// Everything the branch changed since it left this base, uncommitted work included.
    /// `None` looks the base up; a branch without one is compared with `HEAD`.
    Branch(Option<String>),
    /// The work tree against `HEAD`.
    Uncommitted,
    /// Everything since the chat's newest turn started. The branch, before the first turn.
    LatestTurn,
    /// What one turn of the chat changed.
    Turn(u32),
    /// What one local commit changed.
    Commit { id: String, subject: String },
}

impl DiffScope {
    pub(super) fn remembered(scope: DiffViewScope) -> Self {
        match scope {
            DiffViewScope::Branch => Self::Branch(None),
            DiffViewScope::Uncommitted => Self::Uncommitted,
            DiffViewScope::LatestTurn => Self::LatestTurn,
        }
    }

    /// The choice other chats open with; one turn or commit is no use to them.
    pub(super) fn to_remember(&self) -> Option<DiffViewScope> {
        match self {
            Self::Branch(_) => Some(DiffViewScope::Branch),
            Self::Uncommitted => Some(DiffViewScope::Uncommitted),
            Self::LatestTurn => Some(DiffViewScope::LatestTurn),
            Self::Turn(_) | Self::Commit { .. } => None,
        }
    }

    pub(super) fn of_a_turn(&self) -> bool {
        matches!(self, Self::LatestTurn | Self::Turn(_))
    }

    /// Whether the new side is the work tree, so its files can be edited.
    pub(super) fn ends_at_work_tree(&self) -> bool {
        matches!(self, Self::Branch(_) | Self::Uncommitted | Self::LatestTurn)
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Turn(number) => format!("Turn {number}"),
            Self::Commit { subject, .. } => subject.clone(),
            other => other.to_remember().unwrap_or_default().label().to_string(),
        }
    }
}

/// One turn of the chat, by the checkpoint taken when it started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Turn {
    pub(super) number: u32,
    from: String,
    /// The start of the turn after it. `None` for the newest one, which ends at the work tree.
    // shortcut: edits made by hand between two turns count for the earlier one; take a second
    // checkpoint when a turn ends if that matters.
    to: Option<String>,
    pub(super) started_at: u64,
}

/// The turns of `thread` among a repository's checkpoints (oldest first). The checkpoints are
/// shared by every work tree and every chat of the repository.
pub(super) fn turns(checkpoints: &[perihelion_git::Checkpoint], thread: &str) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for checkpoint in checkpoints {
        let Some(number) = checkpoint
            .label
            .strip_prefix("run-")
            .and_then(|label| label.split_once(' '))
            .filter(|(_, owner)| *owner == thread)
            .and_then(|(number, _)| number.parse().ok())
        else {
            continue;
        };
        // After a rewind the turns start over from the one rewound to.
        turns.retain(|turn| turn.number < number);
        if let Some(last) = turns.last_mut() {
            last.to.get_or_insert_with(|| checkpoint.id.clone());
        }
        turns.push(Turn {
            number,
            from: checkpoint.id.clone(),
            to: None,
            started_at: checkpoint.created_at_ms,
        });
    }
    turns
}

/// One read of a scope: its files and their diffs.
pub(super) struct ScopeChanges {
    /// What the files' paths start from; the folder read may be inside the repository.
    pub(super) root: PathBuf,
    pub(super) shown: Shown,
    pub(super) changes: Vec<FileChange>,
    pub(super) patch: String,
    pub(super) diff: Result<FileDiff, String>,
    /// The repositories that could not be read, each with why; the others are here.
    pub(super) unread: String,
}

/// What a read compared, once the turn and the base were looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shown {
    pub(super) scope: DiffScope,
    /// What the branch is measured against; `None` is `HEAD`.
    pub(super) base: Option<String>,
    pub(super) turn: Option<u32>,
}

impl Shown {
    /// Before the first read, or after one that failed.
    pub(super) fn nothing(scope: DiffScope) -> Self {
        Self {
            base: match &scope {
                DiffScope::Branch(base) => base.clone(),
                _ => None,
            },
            scope,
            turn: None,
        }
    }

    /// Whether the diff is the work tree against `HEAD`: only then do its hunks fit staging
    /// and reverting.
    pub(super) fn against_head(&self) -> bool {
        match self.scope {
            DiffScope::Uncommitted => true,
            DiffScope::Branch(_) => self.base.is_none(),
            _ => false,
        }
    }
}

/// The checkpoints of `worktree`, oldest first. The repository's other folders have their
/// own: comparing with one of those, or restoring it, would mix two folders.
fn checkpoints_of(worktree: &Path) -> Vec<perihelion_git::Checkpoint> {
    let mut checkpoints = perihelion_git::list_checkpoints(worktree).unwrap_or_default();
    checkpoints.retain(|checkpoint| checkpoint.taken_in(worktree) != Some(false));
    checkpoints
}

/// Reads the files and diffs of `scope`. Runs on the background executor.
pub(super) fn read_scope(
    worktree: &Path,
    thread: Option<&str>,
    scope: &DiffScope,
    ignore_whitespace: bool,
) -> Result<ScopeChanges, String> {
    let root = perihelion_git::Repo::discover(worktree)
        .map_err(|error| error.to_string())?
        .root()
        .to_path_buf();
    let turn = match (scope, thread) {
        (DiffScope::LatestTurn | DiffScope::Turn(_), Some(thread)) => {
            let checkpoints = checkpoints_of(worktree);
            let mut turns = turns(&checkpoints, thread);
            match scope {
                DiffScope::Turn(number) => turns.into_iter().find(|turn| turn.number == *number),
                _ => turns.pop(),
            }
        }
        _ => None,
    };
    let scope = if scope.of_a_turn() && turn.is_none() {
        DiffScope::Branch(None)
    } else {
        scope.clone()
    };
    let base = match &scope {
        DiffScope::Branch(Some(base)) => Some(base.clone()),
        DiffScope::Branch(None) => perihelion_git::branch_base(worktree).ok().flatten(),
        _ => None,
    };
    let range = match (&scope, &turn, &base) {
        (DiffScope::Commit { id, .. }, ..) => DiffRange::Commit(id),
        (_, Some(turn), _) => match &turn.to {
            Some(to) => DiffRange::Checkpoints(&turn.from, to),
            None => DiffRange::Checkpoint(&turn.from),
        },
        (_, _, Some(base)) => DiffRange::BranchBase(base),
        _ => DiffRange::Uncommitted,
    };
    let diff = |ignore| {
        perihelion_git::diff_range(worktree, range, ignore).map_err(|error| error.to_string())
    };
    // Against `HEAD` the list comes from git's status, which tells new from untracked.
    let status = match range {
        DiffRange::Uncommitted => {
            Some(perihelion_git::status(worktree).map_err(|error| error.to_string())?)
        }
        _ => None,
    };
    let full = diff(false)?;
    let mut changes = status.unwrap_or_else(|| changes_from_patch(&full));
    changes.sort_by(|a, b| tree_order(&a.path, &b.path));
    let patch = if ignore_whitespace {
        diff(true)?
    } else {
        full.clone()
    };
    let parsed = file_diff_from_patch(&patch).map(|mut parsed| {
        if ignore_whitespace {
            // Reverting numbers the hunks of the full patch, whatever is on screen.
            let shown = std::mem::replace(&mut parsed.hunks, hunk_summaries(&full));
            mark_hidden_whitespace(&mut parsed.hunks, &shown);
            let shown: HashSet<String> = parsed
                .files
                .iter()
                .map(|file| file.path().to_string())
                .collect();
            parsed.files.extend(
                file_diff_from_patch(&headers_only(&full))
                    .into_iter()
                    .flat_map(|headers| headers.files)
                    .filter(|file| !shown.contains(file.path().as_ref())),
            );
        }
        parsed
            .files
            .sort_by(|a, b| tree_order(a.path().as_ref(), b.path().as_ref()));
        parsed
    });
    Ok(ScopeChanges {
        root,
        shown: Shown {
            turn: turn.map(|turn| turn.number),
            scope,
            base,
        },
        changes,
        patch,
        diff: parsed,
        unread: String::new(),
    })
}

/// The folder each repository's files are under when all are shown at once. A project
/// renamed later can have the name of a linked repository, so a second one gets a number.
pub(super) fn folder_names(repositories: &[(SharedString, PathBuf)]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (name, _) in repositories {
        let name = perihelion_git::prefix_of(name);
        let numbered = (2..).map(|n| format!("{name}-{n}"));
        let free = std::iter::once(name.clone())
            .chain(numbered)
            .find(|name| !names.contains(name));
        names.extend(free);
    }
    names
}

/// The same turn of every repository as one patch, each file under its repository's
/// name. It is only read: nothing is staged, reverted, edited or commented there.
pub(super) fn read_all(
    repositories: &[(SharedString, PathBuf)],
    thread: Option<&str>,
    scope: &DiffScope,
    ignore_whitespace: bool,
) -> Result<ScopeChanges, String> {
    // The latest turn is one for all of them: a repository without it has none to show.
    let number = match scope {
        DiffScope::Turn(number) => Some(*number),
        _ => repositories
            .iter()
            .filter_map(|(_, root)| turns(&checkpoints_of(root), thread.unwrap_or_default()).pop())
            .max_by_key(|turn| (turn.started_at, turn.number))
            .map(|turn| turn.number),
    };
    let (mut changes, mut patch) = (Vec::new(), String::new());
    let mut unread = Vec::new();
    for (prefix, (_, root)) in folder_names(repositories).iter().zip(repositories) {
        let Some(number) = number else { break };
        let read = read_scope(root, thread, &DiffScope::Turn(number), ignore_whitespace);
        let read = match read.and_then(|read| match &read.diff {
            Err(error) => Err(error.clone()),
            Ok(_) => Ok(read),
        }) {
            Ok(read) => read,
            // One that was moved or deleted does not hide the others.
            Err(error) => {
                unread.push(format!("{prefix}: {error}"));
                continue;
            }
        };
        if read.shown.turn != Some(number) {
            continue;
        }
        let moved = perihelion_git::prefix_patch(&read.patch, prefix);
        if !moved.is_empty() && !patch.is_empty() && !patch.ends_with('\n') {
            patch.push('\n');
        }
        patch.push_str(&moved);
        // The list, not the patch, knows a file whose only change is left out of it.
        changes.extend(read.changes.into_iter().map(|mut change| {
            change.path = format!("{prefix}/{}", change.path);
            change.old_path = change.old_path.map(|old| format!("{prefix}/{old}"));
            change
        }));
    }
    changes.sort_by(|a, b| tree_order(&a.path, &b.path));
    let diff = file_diff_from_patch(&patch).map(|mut parsed| {
        parsed
            .files
            .sort_by(|a, b| tree_order(a.path().as_ref(), b.path().as_ref()));
        parsed
    });
    Ok(ScopeChanges {
        root: PathBuf::new(),
        shown: Shown {
            scope: scope.clone(),
            base: None,
            turn: number,
        },
        changes,
        patch,
        diff,
        unread: unread.join("; "),
    })
}

/// Marks the hunks that change more lines than the same hunk on screen, in `shown`.
fn mark_hidden_whitespace(
    hunks: &mut HashMap<String, Arc<Vec<HunkSummary>>>,
    shown: &HashMap<String, Arc<Vec<HunkSummary>>>,
) {
    fn changed(hunk: &HunkSummary) -> Vec<&perihelion_git::DiffLine> {
        let changes = |line: &&perihelion_git::DiffLine| line.kind != DiffLineKind::Context;
        hunk.hunk.lines.iter().filter(changes).collect()
    }
    for (path, hunks) in hunks {
        let shown = shown.get(path).map_or(&[][..], |shown| shown.as_slice());
        for hunk in Arc::make_mut(hunks) {
            hunk.hides_whitespace = !shown.iter().any(|seen| changed(seen) == changed(hunk));
        }
    }
}

/// `patch` without its hunks: every changed file, and nothing about its lines.
fn headers_only(patch: &str) -> String {
    let mut in_hunk = false;
    patch
        .split_inclusive('\n')
        .filter(|line| {
            if line.starts_with("diff --git ") {
                in_hunk = false;
            } else if line.starts_with("@@ ") {
                in_hunk = true;
            }
            !in_hunk && !line.starts_with("--- ") && !line.starts_with("+++ ")
        })
        .collect()
}

/// What the header's menus list. A failed read just leaves a menu short; the change list
/// reports real git problems.
#[derive(Default)]
pub(super) struct RepoFacts {
    pub(super) checkpoints: Vec<perihelion_git::Checkpoint>,
    pub(super) turns: Vec<Turn>,
    /// The branch checked out, unless `HEAD` is detached.
    pub(super) branch: Option<String>,
    /// What the branch can be compared with.
    pub(super) refs: Vec<String>,
    /// The branch's own commits, newest first.
    pub(super) commits: Vec<perihelion_git::CommitInfo>,
    /// Older commits were left out of `commits`.
    pub(super) commits_truncated: bool,
}

pub(super) fn read_facts(worktree: &Path, thread: Option<&str>) -> RepoFacts {
    let checkpoints = checkpoints_of(worktree);
    let (commits, commits_truncated) = perihelion_git::branch_commits(worktree).unwrap_or_default();
    let branch = perihelion_git::Repo::discover(worktree)
        .and_then(|repo| repo.current_branch())
        .ok()
        .flatten();
    let mut refs = perihelion_git::comparison_refs(worktree).unwrap_or_default();
    refs.retain(|name| Some(name) != branch.as_ref());
    RepoFacts {
        turns: thread.map_or_else(Vec::new, |thread| turns(&checkpoints, thread)),
        checkpoints,
        branch,
        refs,
        commits,
        commits_truncated,
    }
}

impl ReviewView {
    /// The chat the review belongs to, whose turns its scope menu lists.
    pub(crate) fn set_thread(&mut self, thread: &str, cx: &mut Context<Self>) {
        if self.thread.as_deref() == Some(thread) {
            return;
        }
        // The turns on screen are another chat's. An open editor keeps its text.
        if self.scope.of_a_turn() && self.thread.is_some() {
            self.clear_changes(cx);
        }
        self.thread = Some(thread.to_string());
        if matches!(self.scope, DiffScope::Turn(_)) {
            self.scope = DiffScope::Branch(None);
        }
        self.load_changes(cx);
    }

    /// Compares something else and reads the file list again.
    pub(super) fn set_scope(&mut self, scope: DiffScope, cx: &mut Context<Self>) {
        if self.scope == scope || self.unsaved_edit_blocks("changing the diff scope", cx) {
            return;
        }
        self.scope = scope;
        self.reset_editor();
        self.clear_changes(cx);
        self.load_changes(cx);
    }

    /// Takes everything read off the screen, for when it is no answer to what is asked now.
    pub(super) fn clear_changes(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Loading;
        self.changes = Arc::default();
        self.selected = None;
        self.toggled.clear();
        self.clear_diff(cx);
    }

    /// A pick from the scope menu, which other chats open with too.
    pub(super) fn pick_scope(&mut self, scope: DiffScope, cx: &mut Context<Self>) {
        self.set_scope(scope.clone(), cx);
        if let Some(remember) = scope.to_remember().filter(|_| self.scope == scope) {
            cx.emit(ReviewEvent::ViewChanged(ViewChange::Scope(remember)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_checkpoints_of_the_open_folder_are_offered() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir(&main).unwrap();
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .args(["-c", "user.name=T", "-c", "user.email=t@localhost"])
                .args(args)
                .current_dir(&main)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&["worktree", "add", "-q", "../other"]);
        let other = dir.path().join("other");
        std::fs::write(other.join("theirs.txt"), "theirs").unwrap();
        perihelion_git::create_checkpoint(&main, "run-1 t").unwrap();
        perihelion_git::create_checkpoint(&other, "run-2 t").unwrap();
        let labels = |folder: &Path| {
            let found = read_facts(folder, Some("t"));
            let turns: Vec<u32> = found.turns.iter().map(|turn| turn.number).collect();
            (
                found.checkpoints[0].label.clone(),
                found.checkpoints.len(),
                turns,
            )
        };
        assert_eq!(labels(&main), ("run-1 t".to_string(), 1, vec![1]));
        assert_eq!(labels(&other), ("run-2 t".to_string(), 1, vec![2]));
    }

    fn checkpoint(id: &str, label: &str) -> perihelion_git::Checkpoint {
        perihelion_git::Checkpoint {
            id: id.into(),
            reference: String::new(),
            label: label.into(),
            created_at_ms: 0,
            folder: None,
        }
    }

    #[test]
    fn turns_belong_to_their_chat_and_end_where_the_next_begins() {
        let checkpoints = [
            checkpoint("a1", "run-1 a"),
            checkpoint("b1", "run-1 b"),
            checkpoint("manual", "before refactor"),
            checkpoint("a2", "run-2 a"),
            checkpoint("a3", "run-3 a"),
        ];
        let ends =
            |checkpoints: &[perihelion_git::Checkpoint]| -> Vec<(u32, String, Option<String>)> {
                turns(checkpoints, "a")
                    .into_iter()
                    .map(|turn| (turn.number, turn.from, turn.to))
                    .collect()
            };
        let turn = |number, from: &str, to: Option<&str>| {
            (number, from.to_string(), to.map(str::to_string))
        };
        assert_eq!(
            ends(&checkpoints),
            [
                turn(1, "a1", Some("a2")),
                turn(2, "a2", Some("a3")),
                turn(3, "a3", None),
            ]
        );
        // Rewound to turn 2 and sent again.
        let mut rewound = checkpoints.to_vec();
        rewound.push(checkpoint("again", "run-2 a"));
        assert_eq!(
            ends(&rewound),
            [turn(1, "a1", Some("a2")), turn(2, "again", None)]
        );
    }

    #[test]
    fn scopes_read_like_their_menu_items() {
        assert_eq!(DiffScope::Branch(Some("main".into())).label(), "Changes");
        assert_eq!(DiffScope::Uncommitted.label(), "Uncommitted");
        assert_eq!(DiffScope::LatestTurn.label(), "Latest turn");
        assert_eq!(DiffScope::Turn(4).label(), "Turn 4");
        for scope in DiffViewScope::ALL {
            assert_eq!(DiffScope::remembered(*scope).to_remember(), Some(*scope));
        }
    }
}

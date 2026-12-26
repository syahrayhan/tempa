//! `worktreeLayout`: a project's own commands to make and remove a chat's
//! worktrees, declared in `perihelion.json`:
//!
//! ```json
//! { "worktreeLayout": { "create": "./new-workspace.sh", "remove": "./drop-workspace.sh" } }
//! ```
//!
//! The chat gets an empty folder, `PERIHELION_WORKTREE_ROOT`. `create` runs in
//! the project folder and makes linked worktrees on
//! `PERIHELION_WORKTREE_BRANCH` in it: the project's at
//! `PERIHELION_WORKTREE_PROJECT_PATH`, another repository's beside it at
//! `$PERIHELION_WORKTREE_PROJECT_PATH+<name>`.
//!
//! The commands are untrusted text from the repository. They run only after
//! the user allowed exactly these strings on this computer
//! ([`Engine::trust_project_scripts`]), and what `create` made is taken only
//! when it checks out.

mod left;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use perihelion_core::{Project, ProjectId, ThreadId};
use serde::{Deserialize, Serialize};

use crate::check::run_shell;
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::repos::linked_worktree_dir;
use crate::settings::RuntimeMode;
use crate::worktree_setup::ProjectConfig;

/// How long one command may take, as in T3 Code.
const TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// One command at a time per project: they share the project folder.
static TURNS: LazyLock<Mutex<HashMap<ProjectId, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);

/// The commands of `worktreeLayout`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeLayout {
    pub create: Option<String>,
    pub remove: Option<String>,
}

fn turn(project_id: &ProjectId) -> Arc<Mutex<()>> {
    let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
    turns.entry(project_id.clone()).or_default().clone()
}

/// The chat's own folder, when `dir` is a checkout in one a layout filled:
/// `<name>` or `<name>+<repository>` in a folder called `<name>`.
pub(crate) fn layout_root(dir: &Path) -> Option<&Path> {
    let name = dir.file_name()?.to_str()?;
    let name = name.split_once('+').map_or(name, |(own, _)| own);
    dir.parent()
        .filter(|root| root.file_name().is_some_and(|folder| folder == name))
}

/// The git directory all worktrees of the repository `dir` is in share.
pub(crate) fn common_dir(dir: &Path) -> Option<PathBuf> {
    let own = perihelion_git::git_dir(dir).ok()?;
    match std::fs::read_to_string(own.join("commondir")) {
        Ok(common) => own.join(common.trim()).canonicalize().ok(),
        Err(_) => own.canonicalize().ok(),
    }
}

/// What the command gets to know `base` by. A linked repository may have no
/// remote: then the branch goes by its plain name, which all of them can have,
/// unless the project, the first of `checkouts`, lacks it itself.
fn base_name<'a>(base: &'a str, checkouts: &[(PathBuf, PathBuf)]) -> &'a str {
    let Some(remote) = base.strip_prefix("refs/remotes/") else {
        return base.strip_prefix("refs/heads/").unwrap_or(base);
    };
    let known = |(source, _): &(PathBuf, PathBuf)| {
        perihelion_git::remote_branch_exists(source, remote).is_ok_and(|there| there)
    };
    let own = |plain: &str| {
        checkouts.first().is_some_and(|(project, _)| {
            perihelion_git::branch_exists(project, plain).is_ok_and(|there| there)
        })
    };
    match remote.split_once('/') {
        Some((_, plain)) if !checkouts.iter().all(known) && own(plain) => plain,
        _ => remote,
    }
}

/// The paths git lists as worktrees of `repo`.
fn listed(repo: &perihelion_git::Repo) -> Result<BTreeSet<PathBuf>> {
    Ok(repo.list_worktrees()?.into_iter().map(|w| w.path).collect())
}

/// Why `dir` is not a checkout the chat can take: a real folder inside
/// `root`, a linked worktree of the repository at `source`, on `branch`.
fn refusal(dir: &Path, source: &Path, root: &Path, branch: &str) -> Option<String> {
    let check = || {
        if !std::fs::symlink_metadata(dir).ok()?.is_dir() {
            return None;
        }
        let real = dir.canonicalize().ok()?;
        if !real.starts_with(root.canonicalize().ok()?) {
            return None;
        }
        let repo = perihelion_git::Repo::discover(source).ok()?;
        let linked = repo.list_worktrees().ok()?.into_iter().any(|worktree| {
            !worktree.is_main
                && worktree.branch.as_deref() == Some(branch)
                && worktree.path.canonicalize().is_ok_and(|path| path == real)
        });
        (linked && common_dir(&real)? == common_dir(source)?).then_some(())
    };
    check().is_none().then(|| {
        format!(
            "{} is not a Git worktree of {} on the branch {branch}",
            dir.display(),
            source.display()
        )
    })
}

/// The first checkout at or below `dir`, links not followed.
fn checkout_below(dir: &Path) -> Option<PathBuf> {
    let mut folders = vec![dir.to_path_buf()];
    for _ in 0..10_000 {
        let folder = folders.pop()?;
        if folder.join(".git").symlink_metadata().is_ok() {
            return Some(folder);
        }
        let entries = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        folders.extend(
            entries
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.path()),
        );
    }
    None
}

/// The paths directly in `dir`.
fn entries(dir: &Path) -> Result<BTreeSet<PathBuf>> {
    std::fs::read_dir(dir)
        .and_then(|entries| entries.map(|e| e.map(|e| e.path())).collect())
        .map_err(|e| Error::io(format!("reading {}", dir.display()), e))
}

/// Whether every checkout in a chat's folder may go. `remove` gets the whole
/// folder. `checkouts` are (repository, its place in the folder).
fn all_may_go(root: &Path, checkouts: &[(PathBuf, PathBuf)]) -> Result<bool> {
    Ok(entries(root)?.iter().all(|path| {
        let mut here = checkouts.iter().filter(|(_, dir)| dir == path).peekable();
        // What is not a checkout is up to `left::holding`.
        here.peek().is_none()
            || here.any(|(source, dir)| {
                !dir.is_symlink()
                    && dir.join(".git").is_file()
                    && common_dir(dir).is_some_and(|own| Some(own) == common_dir(source))
                    && perihelion_git::is_removable(dir).is_ok_and(|yes| yes)
            })
    }))
}

/// A branch and its tip: (repository, name, commit).
type Tip = (PathBuf, String, String);

/// The branches of the chat's checkouts, and `chat_branch` in every
/// repository, whose commits exist only there.
fn only_here(checkouts: &[(PathBuf, PathBuf)], chat_branch: &str) -> Result<Vec<Tip>> {
    let mut tips = Vec::new();
    for (source, dir) in checkouts {
        // Unknown: then only what was pushed counts as safe.
        let default = perihelion_git::Repo::discover(source)?
            .default_branch()
            .unwrap_or_default();
        let mut names = BTreeSet::new();
        names.extend((!chat_branch.is_empty()).then(|| chat_branch.to_owned()));
        if dir.symlink_metadata().is_ok() {
            names.extend(
                match perihelion_git::Repo::discover(dir)?.current_branch()? {
                    Some(name) => Some(name),
                    None => perihelion_git::branch_holding_head(dir)?,
                },
            );
        }
        for name in names {
            if let Some(tip) = perihelion_git::branch_tip(source, &name)?
                && !perihelion_git::branch_is_safe(source, &name, &default)?
            {
                tips.push((source.clone(), name, tip));
            }
        }
    }
    Ok(tips)
}

/// Puts back every branch of `tips` that is gone or has lost its commits.
/// Returns what the user has to be told.
fn put_back(tips: &[Tip]) -> Vec<String> {
    // Also when the chat's work was stopped.
    perihelion_git::cancellable(Arc::default(), || {
        tips.iter()
            .filter_map(|(source, name, tip)| {
                let repo = source.file_name().unwrap_or(source.as_os_str());
                let repo = repo.to_string_lossy();
                match perihelion_git::keep_branch(source, name, tip) {
                    Ok(at) if at == *name => None,
                    Ok(at) => Some(format!(
                        "The branch {name} of {repo} now stands for other commits, so those of \
                         the chat are on {at}."
                    )),
                    Err(error) => Some(format!(
                        "The branch {name} of {repo} could not be put back at {tip}: {error}"
                    )),
                }
            })
            .collect()
    })
}

/// What `remove` of a layout would be run on.
struct Removal {
    command: String,
    checkouts: Vec<(PathBuf, PathBuf)>,
    linked: Vec<String>,
}

/// Runs `command` of a layout in the project folder.
fn run(command: &str, project_root: &Path, env: &[(String, String)]) -> Result<()> {
    // Git variables this process inherited would point the command elsewhere.
    let script = format!("unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR\n{command}");
    let mut env = env.to_vec();
    let path = perihelion_acp::login_path().to_string_lossy().into_owned();
    env.push(("PATH".to_owned(), path));
    let done = run_shell("/bin/sh", &["-c"], &script, project_root, &env, TIMEOUT);
    if done.passed {
        return Ok(());
    }
    let why = if done.timed_out {
        "took longer than 10 minutes".to_owned()
    } else {
        format!(
            "failed with exit code {}:\n{}",
            done.exit_code.map_or("none".to_owned(), |c| c.to_string()),
            done.tail(8)
        )
    };
    Err(Error::Invalid(format!(
        "The project's worktree layout command {why}"
    )))
}

impl Engine {
    /// The layout the project's `perihelion.json` declares.
    pub(crate) fn project_layout(&self, project: &Project) -> Option<WorktreeLayout> {
        if self
            .managed_policy()
            .is_some_and(|p| !p.allows_layout_commands())
        {
            return None;
        }
        ProjectConfig::load(Path::new(&project.root_path))
            .ok()?
            .layout()
    }

    /// The layout as the file holds it now, if the user allowed exactly this.
    fn approved_layout(&self, project: &Project) -> Result<Option<WorktreeLayout>> {
        if self
            .managed_policy()
            .is_some_and(|p| !p.allows_layout_commands())
        {
            return Ok(None);
        }
        let config = ProjectConfig::load(Path::new(&project.root_path))?;
        let Some(layout) = config.layout() else {
            return Ok(None);
        };
        if !self.scripts_allowed(&project.id, &config.fingerprint())? {
            return Err(Error::LayoutNotAllowed);
        }
        Ok(Some(layout))
    }

    /// Where the project checkout of a new worktree goes: `dir` itself, or a
    /// folder of the same name inside it when the project lays it out.
    pub(crate) fn laid_out_dir(&self, project: &Project, dir: PathBuf) -> PathBuf {
        match (self.project_layout(project), dir.file_name()) {
            (Some(_), Some(leaf)) => dir.join(leaf),
            _ => dir,
        }
    }

    /// An agent gets a project's own layout command run only from a chat in
    /// Full access.
    pub(crate) fn refuse_agent_layout(
        &self,
        project_id: &ProjectId,
        asker: Option<&ThreadId>,
    ) -> Result<()> {
        let project = self.project_of(project_id)?;
        if self.project_layout(&project).is_some()
            && self.caller_runtime_mode(asker) != RuntimeMode::FullAccess
        {
            return Err(Error::Invalid(
                "This project makes its worktrees with its own command, which an agent can \
                 only have run from a chat in Full access."
                    .into(),
            ));
        }
        Ok(())
    }

    /// Has the project's `create` command make the worktrees of chat `id` at
    /// `dir`, on `branch`, and takes them when they check out. A failure takes
    /// back the clean checkouts it made. Blocking.
    pub(crate) fn lay_out(
        &self,
        project: &Project,
        id: &ThreadId,
        (dir, branch): (&Path, &str),
        base: Option<&str>,
    ) -> Result<()> {
        let root = layout_root(dir)
            .ok_or_else(|| Error::Invalid(format!("{} has no layout folder", dir.display())))?;
        // Refused before anything is made or waited for.
        self.approved_layout(project)?;
        let turn = turn(&project.id);
        let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
        // The wait can be long: the file and the approval are read again, and
        // only the text that passes now is run.
        let command = self
            .approved_layout(project)?
            .and_then(|layout| layout.create)
            .ok_or_else(|| Error::Invalid("worktreeLayout changed. Send again.".into()))?;

        let left_out = self.repos_left_out(id)?;
        let mut checkouts = vec![(PathBuf::from(&project.root_path), dir.to_path_buf())];
        for repo in self.linked_repos(&project.id)? {
            let source = PathBuf::from(&repo.root_path);
            // One without a commit has nothing to branch from.
            let born = perihelion_git::Repo::discover(&source)
                .and_then(|git| git.head_commit())
                .is_ok_and(|head| head.is_some());
            if born && !left_out.contains(&repo.root_path) {
                checkouts.push((source, linked_worktree_dir(dir, &repo.name)));
            }
        }
        std::fs::create_dir_all(root)
            .map_err(|e| Error::io(format!("creating {}", root.display()), e))?;
        if root.is_symlink() {
            return Err(Error::Invalid(format!("{} is a link.", root.display())));
        }
        let _use = self.use_folder(root)?;
        let repos = checkouts
            .iter()
            .map(|(source, _)| perihelion_git::Repo::discover(source))
            .collect::<perihelion_git::Result<Vec<_>>>()?;
        let before = repos.iter().map(listed).collect::<Result<Vec<_>>>()?;
        let there = entries(root)?;
        let previous = self.layout_left(root)?;
        let was: BTreeMap<PathBuf, left::Made> = there
            .iter()
            .filter(|path| checkouts.iter().all(|(_, dir)| dir != *path))
            .filter_map(|path| Some((path.clone(), left::state(path)?)))
            .collect();

        let text = |path: &Path| path.to_string_lossy().into_owned();
        let base = base.map_or("", |base| base_name(base, &checkouts));
        let sources: Vec<String> = checkouts[1..].iter().map(|(s, _)| text(s)).collect();
        let env: Vec<(String, String)> = [
            ("PROJECT_ROOT", project.root_path.clone()),
            ("WORKTREE_ROOT", text(root)),
            ("WORKTREE_PROJECT_PATH", text(dir)),
            ("WORKTREE_BRANCH", branch.to_owned()),
            ("WORKTREE_BASE", base.to_owned()),
            ("WORKTREE_REPOSITORIES", sources.join("\n")),
        ]
        .into_iter()
        .map(|(name, value)| (format!("PERIHELION_{name}"), value))
        .collect();

        let made = run(&command, Path::new(&project.root_path), &env)
            .and_then(|()| self.adopt(&checkouts, &repos, &before, &there, (root, branch)))
            .and_then(|()| {
                let mut now = entries(root)?;
                now.retain(|path| checkouts.iter().all(|(_, dir)| dir != path));
                self.set_layout_left(root, &left::record(&previous, &there, &was, &now))
            });
        if made.is_err() {
            // Git must work also when the chat's work was stopped.
            perihelion_git::cancellable(Arc::default(), || {
                self.roll_back(&repos, &before, root);
            });
        }
        made
    }

    /// Checks what `create` left. The project's checkout has to be there.
    fn adopt(
        &self,
        checkouts: &[(PathBuf, PathBuf)],
        repos: &[perihelion_git::Repo],
        before: &[BTreeSet<PathBuf>],
        there: &BTreeSet<PathBuf>,
        (root, branch): (&Path, &str),
    ) -> Result<()> {
        let real_root = root
            .canonicalize()
            .map_err(|e| Error::io(format!("opening {}", root.display()), e))?;
        for (index, ((source, dir), repo)) in checkouts.iter().zip(repos).enumerate() {
            let real = dir
                .parent()
                .and_then(|parent| parent.canonicalize().ok())
                .zip(dir.file_name())
                .map(|(parent, name)| parent.join(name));
            // A checkout made elsewhere in the folder would be nobody's.
            if let Some(stray) = listed(repo)?.difference(&before[index]).find(|path| {
                path.starts_with(&real_root) && Some(path.as_path()) != real.as_deref()
            }) {
                return Err(Error::Invalid(format!(
                    "The project's worktree layout command made {}, but the worktree of {} \
                     belongs at {}.",
                    stray.display(),
                    source.display(),
                    dir.display()
                )));
            }
            if std::fs::symlink_metadata(dir).is_err() {
                if index == 0 {
                    return Err(Error::Invalid(format!(
                        "The project's worktree layout command left no worktree at {}.",
                        dir.display()
                    )));
                }
                continue;
            }
            if let Some(why) = refusal(dir, source, root, branch) {
                return Err(Error::Invalid(format!(
                    "The project's worktree layout command must make each checkout with git \
                     worktree add: {why}."
                )));
            }
        }
        // A new checkout of any other repository would be nobody's.
        let other = entries(root)?
            .difference(there)
            .filter(|path| checkouts.iter().all(|(_, dir)| dir != *path))
            .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()))
            .find_map(|path| checkout_below(path));
        if let Some(found) = other {
            let of = common_dir(&found)
                .filter(|common| common.file_name().is_some_and(|name| name == ".git"))
                .and_then(|common| common.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| found.clone());
            return Err(Error::Invalid(format!(
                "The project's worktree layout command made {}, a checkout of the repository {}, \
                 which is not one of the repositories this chat takes.",
                found.display(),
                of.display()
            )));
        }
        for (_, dir) in checkouts {
            if dir.is_dir() {
                self.remember_worktree(dir);
            }
        }
        Ok(())
    }

    /// Takes away the worktrees a failed command added inside `root`. One with
    /// changes or commits of its own stays, and links are not followed: git
    /// lists where a worktree really is.
    fn roll_back(&self, repos: &[perihelion_git::Repo], before: &[BTreeSet<PathBuf>], root: &Path) {
        let Ok(real_root) = root.canonicalize() else {
            return;
        };
        for (repo, before) in repos.iter().zip(before) {
            let Ok(now) = listed(repo) else { continue };
            for path in now.difference(before) {
                if !path.starts_with(&real_root)
                    || !path.canonicalize().is_ok_and(|real| real == *path)
                {
                    continue;
                }
                let removed = perihelion_git::is_removable(path)
                    .map_err(Error::from)
                    .and_then(|clean| match clean {
                        true => self.remove_worktree_at(repo, path, false),
                        false => Err(Error::Invalid("it holds work".into())),
                    });
                if let Err(error) = removed {
                    log::warn!("kept worktree {}: {error}", path.display());
                    self.remember_worktree(path);
                }
            }
        }
        let _ = std::fs::remove_dir(root);
    }

    /// Runs the project's `remove` command before the worktrees of `main` are
    /// taken away. Only when allowed, and only when everything in the chat's
    /// folder may go: the command can't be told what to keep. Returns whether
    /// it ran.
    ///
    /// # Errors
    /// [`Error::FolderHeld`] when something beside the checkouts holds the
    /// folder, so that nothing of it is to be taken away.
    pub(crate) fn run_layout_remove(&self, main: &Path) -> Result<bool> {
        match self.layout_remove(main) {
            Err(error @ Error::FolderHeld { .. }) => Err(error),
            Err(error) => {
                log::warn!("worktree layout remove for {}: {error}", main.display());
                Ok(false)
            }
            ran => ran,
        }
    }

    /// Why the folder of the chat whose checkout is `main` can't be given to
    /// `remove`, when it is something beside the checkouts.
    pub(crate) fn layout_held(&self, main: &Path) -> Option<Error> {
        let (root, project) = self.layout_of(main).ok()??;
        let held = self.removal(&project, root, main).err()?;
        matches!(held, Error::FolderHeld { .. }).then_some(held)
    }

    /// The chat's folder and the project whose layout made `main` in it.
    fn layout_of<'a>(&self, main: &'a Path) -> Result<Option<(&'a Path, Project)>> {
        let (Some(root), Some(shared)) = (layout_root(main), common_dir(main)) else {
            return Ok(None);
        };
        let project = self.projects()?.into_iter().find(|project| {
            common_dir(Path::new(&project.root_path)).as_ref() == Some(&shared)
                && self.project_layout(project).is_some()
        });
        Ok(project.map(|project| (root, project)))
    }

    fn removal(&self, project: &Project, root: &Path, main: &Path) -> Result<Option<Removal>> {
        let Some(command) = self
            .approved_layout(project)?
            .and_then(|layout| layout.remove)
        else {
            return Ok(None);
        };
        if !std::fs::symlink_metadata(root).is_ok_and(|meta| meta.is_dir()) {
            return Ok(None);
        }
        let repos = self.linked_repos(&project.id)?;
        let mut checkouts = vec![(PathBuf::from(&project.root_path), main.to_path_buf())];
        checkouts.extend(repos.iter().map(|repo| {
            let at = linked_worktree_dir(main, &repo.name);
            (PathBuf::from(&repo.root_path), at)
        }));
        let names = left::holding(root, &checkouts, &self.layout_left(root)?)?;
        if !names.is_empty() {
            let root = root.to_path_buf();
            return Err(Error::FolderHeld { root, names });
        }
        Ok(Some(Removal {
            command,
            checkouts,
            linked: repos.into_iter().map(|repo| repo.root_path).collect(),
        }))
    }

    fn layout_remove(&self, main: &Path) -> Result<bool> {
        let Some((root, project)) = self.layout_of(main)? else {
            return Ok(false);
        };
        let turn = turn(&project.id);
        let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
        let Some(removal) = self.removal(&project, root, main)? else {
            return Ok(false);
        };
        if !all_may_go(root, &removal.checkouts)? {
            return Ok(false);
        }
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let branch = perihelion_git::Repo::discover(main)
            .and_then(|git| git.current_branch())?
            .unwrap_or_default();
        // The command may delete branches; the app says their commits stay.
        // shortcut: the tips are in memory, so quitting while it runs leaves
        // them to `git fsck`.
        let tips = only_here(&removal.checkouts, &branch)?;
        let env: Vec<(String, String)> = [
            ("PROJECT_ROOT", project.root_path.clone()),
            ("WORKTREE_ROOT", text(root)),
            ("WORKTREE_PROJECT_PATH", text(main)),
            ("WORKTREE_BRANCH", branch),
            ("WORKTREE_BASE", String::new()),
            ("WORKTREE_REPOSITORIES", removal.linked.join("\n")),
        ]
        .into_iter()
        .map(|(name, value)| (format!("PERIHELION_{name}"), value))
        .collect();
        let ran = run(&removal.command, Path::new(&project.root_path), &env);
        let mut told = put_back(&tips);
        if let Err(error) = &ran {
            told.push(format!(
                "{error}\nWhat it did not take is still in {}.",
                root.display()
            ));
        }
        if !told.is_empty() {
            self.warn_worktree(main, told.join(" "));
        }
        ran?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;

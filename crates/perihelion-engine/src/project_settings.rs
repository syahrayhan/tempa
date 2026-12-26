//! What a project's new chats and worktrees do, and where each value comes
//! from: the project's override, then Settings, then the repository's
//! `perihelion.json`, then what Perihelion does when none says anything.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, MutexGuard};

use perihelion_core::{ProjectId, ThreadId};
use serde::{Deserialize, Serialize};

use crate::engine::AgentChoice;
use crate::engine::disabled_message;
use crate::engine::{Engine, canonical, worktree_dirs};
use crate::error::{Error, Result};
use crate::project_agents::off_for_all;
use crate::threads::Isolation;
use crate::worktree_setup::{OLD_PROJECT_CONFIG_FILE, PROJECT_CONFIG_FILE, ProjectConfig};

/// Worktrees made outside the data folder, so that a cleanup knows its own.
const MADE_KEY: &str = "made_worktrees";

/// The file in a worktree's own git folder that holds its ID.
const ID_FILE: &str = "perihelion-worktree-id";
/// Its name in worktrees made when the app was called Tempa.
const OLD_ID_FILE: &str = "tempa-worktree-id";

/// Where new threads start, as `perihelion.json` says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadEnv {
    Local,
    Worktree,
}

/// How new worktrees fill their submodules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Submodules {
    /// Nested submodules too.
    #[default]
    Recursive,
    /// Only the repository's own.
    TopLevel,
    /// Left empty, for a setup script to handle.
    None,
}

impl Submodules {
    pub const ALL: [Self; 3] = [Self::Recursive, Self::TopLevel, Self::None];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Recursive => "Recursive",
            Self::TopLevel => "Top level only",
            Self::None => "Skip",
        }
    }
}

/// Which level a value came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Project,
    Settings,
    ProjectFile,
    BuiltIn,
}

impl Source {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Project => "This project",
            Self::Settings => "Settings",
            Self::ProjectFile => PROJECT_CONFIG_FILE,
            Self::BuiltIn => "Built-in",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: Source,
}

/// What a project gets where it overrides nothing.
#[derive(Clone, Copy, Debug)]
pub struct InheritedDefaults {
    /// The file [`Source::ProjectFile`] stands for here: `perihelion.json` or `tempa.json`.
    pub file_name: &'static str,
    pub new_worktree: Resolved<bool>,
    pub submodules: Resolved<Submodules>,
    pub start_from_remote: Resolved<bool>,
    pub auto_pull: bool,
    /// Settings' merge method, "" for "Last selected".
    pub merge_method: &'static str,
}

/// The first level that says anything.
pub(crate) fn resolve<T>(
    project: Option<T>,
    settings: Option<T>,
    file: Option<T>,
    built_in: T,
) -> Resolved<T> {
    let (value, source) = [
        (project, Source::Project),
        (settings, Source::Settings),
        (file, Source::ProjectFile),
    ]
    .into_iter()
    .find_map(|(value, source)| Some((value?, source)))
    .unwrap_or((built_in, Source::BuiltIn));
    Resolved { value, source }
}

impl Engine {
    /// The project's `perihelion.json` as checked out; a broken one says nothing
    /// (it is reported where its scripts are used).
    fn project_file(&self, id: &ProjectId) -> Result<ProjectConfig> {
        let project = self.project_of(id)?;
        Ok(ProjectConfig::load(Path::new(&project.root_path)).unwrap_or_default())
    }

    /// The values below the project's own overrides.
    pub fn inherited_defaults(&self, id: &ProjectId) -> Result<InheritedDefaults> {
        let settings = self.settings()?;
        let file = self.project_file(id)?;
        let root = self.project_of(id)?.root_path;
        Ok(InheritedDefaults {
            file_name: ProjectConfig::file_name(Path::new(&root)),
            new_worktree: resolve(
                None,
                settings.default_worktree,
                file.default_thread_env_mode
                    .map(|mode| mode == ThreadEnv::Worktree),
                true,
            ),
            submodules: resolve(
                None,
                settings.worktree_submodules,
                file.worktree_submodules,
                Submodules::default(),
            ),
            start_from_remote: resolve(
                None,
                (!settings.start_worktree_from_remote).then_some(false),
                None,
                true,
            ),
            auto_pull: settings.auto_pull,
            merge_method: crate::pr_prefs::merge_method_name(&settings.merge_method),
        })
    }

    /// Whether new threads of the project get their own worktree.
    pub fn new_worktree(&self, id: &ProjectId) -> Result<Resolved<bool>> {
        let own = self.project_defaults(id)?.new_worktree;
        let inherited = self.inherited_defaults(id)?.new_worktree;
        Ok(own.map_or(inherited, |value| Resolved {
            value,
            source: Source::Project,
        }))
    }

    /// [`Engine::new_worktree`] as the isolation a new thread takes.
    pub fn default_isolation(&self, id: &ProjectId) -> Isolation {
        if self.new_worktree(id).is_ok_and(|resolved| !resolved.value) {
            Isolation::ProjectRoot
        } else {
            Isolation::Worktree
        }
    }

    /// How the project's new worktrees fill submodules. `file` is what the
    /// `perihelion.json` of the checked out commit says.
    pub(crate) fn submodules_for(
        &self,
        id: &ProjectId,
        file: Option<Submodules>,
    ) -> Result<Resolved<Submodules>> {
        Ok(resolve(
            self.project_defaults(id)?.submodules,
            self.settings()?.worktree_submodules,
            file,
            Submodules::default(),
        ))
    }

    /// Whether the project's new branches start at the remote's default branch.
    pub fn start_from_remote(&self, id: &ProjectId) -> Result<bool> {
        Ok(match self.project_defaults(id)?.start_from_remote {
            Some(own) => own,
            None => self.settings()?.start_worktree_from_remote,
        })
    }

    /// The providers turned off for `project`.
    ///
    /// # Errors
    /// When the project defaults cannot be read.
    pub fn providers_off(&self, project: &ProjectId) -> Result<Vec<String>> {
        Ok(self.project_defaults(project)?.disabled_providers)
    }

    /// Refuses `choice` when its provider is turned off for the project of
    /// `thread_id`, by the managed policy, or in Settings and not turned on
    /// there. Everything that starts an agent asks this first.
    ///
    /// # Errors
    /// When the provider is off, or the project cannot be read.
    pub fn check_agent_on(&self, thread_id: &ThreadId, choice: &AgentChoice) -> Result<()> {
        let project = self.thread_of(thread_id)?.project_id;
        if self.providers_off(&project)?.contains(&choice.provider) {
            return Err(Error::Invalid(format!(
                "{} is turned off for this project. Choose another provider, or turn it on in Project defaults.",
                choice.label
            )));
        }
        if !self.policy_allows_provider(&choice.provider) {
            return Err(self.refused_by_policy(&choice.label));
        }
        let custom = self.custom_providers().unwrap_or_default();
        if off_for_all(&self.settings()?, &custom, choice)
            && !self.project_agents_on(&project).contains(&choice.provider)
        {
            return Err(Error::Invalid(disabled_message(&choice.label)));
        }
        Ok(())
    }

    /// The folder new worktrees go in.
    ///
    /// # Errors
    /// When the folder chosen in Settings can no longer hold them.
    pub(crate) fn worktrees_root(&self) -> Result<PathBuf> {
        let chosen = self.settings()?.worktrees_dir;
        Ok(match self.check_worktrees_dir(&chosen)? {
            Some(dir) => dir,
            None => self.data_dir().join("worktrees"),
        })
    }

    /// `input` as a folder for worktrees; `None` for the default. It must be
    /// absolute (`~` allowed), not a drive root, not inside a repository and
    /// not inside Perihelion's data. Reads the disk and runs git.
    ///
    /// # Errors
    /// Says why the folder cannot be used.
    pub fn check_worktrees_dir(&self, input: &str) -> Result<Option<PathBuf>> {
        let input = input.trim();
        if input.is_empty() {
            return Ok(None);
        }
        let refuse = |why: &str| {
            Err(Error::Invalid(format!(
                "The worktree location \"{input}\" {why}. Change it in Settings → Worktrees."
            )))
        };
        let path = match input.strip_prefix("~/") {
            Some(rest) => match std::env::var_os("HOME") {
                Some(home) => PathBuf::from(home).join(rest),
                None => return refuse("needs a home folder"),
            },
            None => PathBuf::from(input),
        };
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return refuse("must be an absolute folder");
        }
        // Where it really is: a link can lead anywhere.
        let Some(existing) = path.ancestors().find(|at| at.exists()) else {
            return refuse("cannot be reached");
        };
        if !existing.is_dir() {
            return refuse("is not a folder");
        }
        let real = canonical(existing);
        let dir = match path.strip_prefix(existing) {
            Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
            _ => real.clone(),
        };
        if dir.parent().is_none() {
            return refuse("must not be a drive root");
        }
        let data = canonical(self.data_dir());
        if dir == data.join("worktrees") {
            return Ok(None);
        }
        if dir.starts_with(&data) {
            return refuse("is inside Perihelion's own data");
        }
        if perihelion_git::Repo::discover(&real).is_ok()
            || real.components().any(|p| p.as_os_str() == ".git")
        {
            return refuse("is inside a git repository");
        }
        Ok(Some(dir))
    }

    /// Records `dir` as made by Perihelion, when it lies outside the data folder:
    /// an ID goes into the worktree's own git folder and beside its path. A
    /// worktree made there by hand later has no such ID.
    pub(crate) fn remember_worktree(&self, dir: &Path) {
        if self.in_data_dir(dir) {
            return;
        }
        let id = ThreadId::generate().0;
        let saved = perihelion_git::git_dir(dir)
            .map_err(Error::from)
            .and_then(|git| {
                std::fs::write(git.join(ID_FILE), &id)
                    .map_err(|e| Error::io("marking the worktree".to_owned(), e))
            })
            .and_then(|()| self.record_worktree(dir, Some(id)));
        if let Err(error) = saved {
            // Kept for good then, never removed by mistake.
            log::warn!("couldn't record the worktree {}: {error}", dir.display());
        }
    }

    /// Drops the ID of a worktree that was removed: whatever is at `dir` from
    /// now on is not Perihelion's. The path stays, so the chat's can be made again.
    pub(crate) fn forget_worktree(&self, dir: &Path) {
        if self.is_recorded_worktree(dir)
            && let Err(error) = self.record_worktree(dir, None)
        {
            log::warn!("couldn't forget the worktree {}: {error}", dir.display());
        }
    }

    fn record_worktree(&self, dir: &Path, id: Option<String>) -> Result<()> {
        let _guard = self.settings_write();
        let mut all = self.recorded_worktrees()?;
        all.insert(canonical(dir), id);
        let json = serde_json::to_string(&all)
            .map_err(|e| Error::Invalid(format!("made worktrees: {e}")))?;
        Ok(self.store().set_setting(MADE_KEY, &json)?)
    }

    /// The paths Perihelion made worktrees at outside the data folder, each with
    /// the ID of the one there now.
    fn recorded_worktrees(&self) -> Result<BTreeMap<PathBuf, Option<String>>> {
        Ok(self
            .store()
            .get_setting(MADE_KEY)?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default())
    }

    /// Whether `dir`, there or not, is a path Perihelion made a worktree at outside
    /// the data folder.
    pub(crate) fn is_recorded_worktree(&self, dir: &Path) -> bool {
        self.recorded_worktrees()
            .is_ok_and(|all| all.contains_key(&canonical(dir)))
    }

    /// Whether `dir` lies where Perihelion keeps its own worktrees.
    fn in_data_dir(&self, dir: &Path) -> bool {
        canonical(dir).starts_with(canonical(&self.data_dir().join("worktrees")))
    }

    /// Whether what is at `dir` now is a worktree Perihelion made: not a link; in
    /// the data folder under a name Perihelion gives (others can add worktrees
    /// there), elsewhere still the one with the recorded ID.
    pub(crate) fn is_made_worktree(&self, dir: &Path) -> bool {
        if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
            return false;
        }
        if self.in_data_dir(dir) {
            return dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| crate::workspace_choice::made_suffix(name).is_some());
        }
        let Some(id) = self
            .recorded_worktrees()
            .ok()
            .and_then(|mut all| all.remove(&canonical(dir)).flatten())
        else {
            return false;
        };
        perihelion_git::git_dir(dir).is_ok_and(|git| {
            [ID_FILE, OLD_ID_FILE]
                .iter()
                .any(|name| std::fs::read_to_string(git.join(name)).is_ok_and(|found| found == id))
        })
    }

    /// Every folder on disk that is a worktree Perihelion made. A location chosen
    /// in Settings can hold other folders, so only marked ones count there.
    pub(crate) fn made_worktrees(&self) -> Vec<PathBuf> {
        let mut all = worktree_dirs(&self.data_dir().join("worktrees"));
        match self.recorded_worktrees() {
            // A removed one keeps its path and no ID.
            Ok(recorded) => all.extend(
                recorded
                    .into_iter()
                    .filter_map(|(dir, id)| id.is_some().then_some(dir)),
            ),
            Err(error) => log::warn!("couldn't read the made worktrees: {error}"),
        }
        all.retain(|dir| self.is_made_worktree(dir));
        all
    }

    /// Removes a worktree of `repo` and drops its record. A link is refused:
    /// git would remove the worktree it points to.
    pub(crate) fn remove_worktree_at(
        &self,
        repo: &perihelion_git::Repo,
        dir: &Path,
        force: bool,
    ) -> Result<()> {
        if dir.is_symlink() {
            return Err(Error::Invalid(format!(
                "{} is a link, not the worktree Perihelion made.",
                dir.display()
            )));
        }
        repo.remove_worktree(dir, force)?;
        self.forget_worktree(dir);
        if let Some(root) = crate::layout::layout_root(dir) {
            // Only when empty.
            let _ = std::fs::remove_dir(root);
        }
        Ok(())
    }
}

impl Engine {
    /// Makes a worktree of the project's repository the way the project asks:
    /// sparse patterns, or a copy-on-write seed. `perihelion.json` and the pattern
    /// file are read from the commit being checked out. Submodules follow with
    /// [`Engine::init_worktree_submodules`].
    pub(crate) fn make_worktree(
        &self,
        repo: &perihelion_git::Repo,
        dir: &Path,
        branch: &str,
        base: Option<&str>,
    ) -> Result<perihelion_git::Worktree> {
        let rev = if perihelion_git::branch_exists(repo.root(), branch)? {
            branch
        } else {
            base.unwrap_or("HEAD")
        };
        let sparse = self.sparse_patterns(repo, rev)?;
        let how = perihelion_git::Checkout {
            sparse: sparse.as_deref(),
            fast: self.settings()?.fast_worktree_checkout,
        };
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::io(format!("creating {}", parent.display()), e))?;
        }
        let worktree = repo.create_worktree_with(dir, branch, base, how)?;
        self.remember_worktree(&worktree.path);
        Ok(worktree)
    }

    /// The patterns `perihelion.json` of `rev` names, if it names any. Both are read
    /// from git, so neither a `..` nor a link reaches outside the repository.
    fn sparse_patterns(&self, repo: &perihelion_git::Repo, rev: &str) -> Result<Option<String>> {
        let Some((name, path)) = committed_config(repo.root(), rev)?
            .and_then(|(name, config)| Some((name, config.worktree_sparse_patterns_path?)))
        else {
            return Ok(None);
        };
        match perihelion_git::committed_file(repo.root(), rev, &path)? {
            Some(patterns) => Ok(Some(patterns)),
            // Checking out everything would be the opposite of what was asked.
            None => Err(Error::Invalid(format!(
                "{name} names the sparse-checkout pattern file \"{path}\", which is not a file in {rev}."
            ))),
        }
    }

    /// Fills the submodules of a new worktree. One that fails leaves the
    /// worktree usable and a warning for [`Engine::take_worktree_warning`].
    pub(crate) fn init_worktree_submodules(&self, id: &ProjectId, dir: &Path) {
        let file = committed_config(dir, "HEAD")
            .ok()
            .flatten()
            .and_then(|(_, config)| config.worktree_submodules);
        let made = self.submodules_for(id, file).and_then(|mode| {
            if mode.value != Submodules::None {
                // A server that never answers would hold the chat for minutes.
                let stop = Arc::new(AtomicBool::new(false));
                self.submodule_checkouts().push(stop.clone());
                let done = perihelion_git::cancellable(stop.clone(), || {
                    perihelion_git::init_submodules(dir, mode.value == Submodules::Recursive)
                });
                self.submodule_checkouts()
                    .retain(|running| !Arc::ptr_eq(running, &stop));
                done?;
            }
            Ok(())
        });
        if let Err(error) = made {
            log::warn!("submodules of {}: {error}", dir.display());
            let folder = dir.file_name().unwrap_or(dir.as_os_str()).to_string_lossy();
            let warning = format!(
                "Couldn't check out every submodule of {folder}: {error}. Run git submodule update --init there."
            );
            self.warn_worktree(dir, warning);
        }
    }

    /// Keeps `warning` about the worktree at `dir` for
    /// [`Engine::take_worktree_warning`].
    pub(crate) fn warn_worktree(&self, dir: &Path, warning: String) {
        self.inner
            .worktree_warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(canonical(dir), warning);
    }

    fn submodule_checkouts(&self) -> MutexGuard<'_, Vec<Arc<AtomicBool>>> {
        self.inner
            .submodule_checkouts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether git is checking out the submodules of a new worktree.
    pub fn submodules_running(&self) -> bool {
        !self.submodule_checkouts().is_empty()
    }

    /// Stops every submodule checkout that runs. The worktrees stay, each with
    /// its warning.
    pub fn stop_submodule_checkouts(&self) {
        for stop in self.submodule_checkouts().iter() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    /// What went wrong with the worktrees of `thread_id`, those of linked
    /// repositories too, told once.
    pub fn take_worktree_warnings(&self, thread_id: &ThreadId) -> Option<String> {
        let thread = self.thread_of(thread_id).ok()?;
        let warnings: Vec<String> = self
            .thread_worktrees(&thread)
            .ok()?
            .iter()
            .filter_map(|dir| self.take_worktree_warning(dir))
            .collect();
        (!warnings.is_empty()).then(|| warnings.join(" "))
    }

    /// What went wrong making the worktree at `dir`, told once.
    pub fn take_worktree_warning(&self, dir: &Path) -> Option<String> {
        self.inner
            .worktree_warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&canonical(dir))
    }
}

/// `perihelion.json` as committed in `rev`; a broken one says nothing.
fn committed_config(dir: &Path, rev: &str) -> Result<Option<(&'static str, ProjectConfig)>> {
    for name in [PROJECT_CONFIG_FILE, OLD_PROJECT_CONFIG_FILE] {
        if let Some(text) = perihelion_git::committed_file(dir, rev, name)? {
            return Ok(serde_json::from_str(&text)
                .inspect_err(|e| log::warn!("{name} is not valid: {e}"))
                .ok()
                .map(|config| (name, config)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectDefaults;
    use perihelion_core::Project;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn commit(root: &Path) {
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "change"]);
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        write(dir, "src/a", "a");
        write(dir, "docs/b", "b");
        commit(dir);
    }

    fn project() -> (tempfile::TempDir, Engine, Project) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("app");
        repo(&root);
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&root).unwrap();
        (tmp, engine, project)
    }

    fn thread_dir(engine: &Engine, project: &Project) -> PathBuf {
        let thread = engine
            .create_thread(&project.id, "t", Isolation::Worktree)
            .unwrap();
        PathBuf::from(thread.worktree_path.unwrap())
    }

    #[test]
    fn a_projects_own_choice_to_start_from_remote_wins() {
        let (_tmp, engine, project) = project();
        let from_remote = || engine.start_from_remote(&project.id).unwrap();
        let inherited = || {
            let defaults = engine.inherited_defaults(&project.id).unwrap();
            defaults.start_from_remote
        };
        let expect = |value, source| Resolved { value, source };
        assert!(from_remote());
        assert_eq!(inherited(), expect(true, Source::BuiltIn));
        engine
            .update_settings(|s| s.start_worktree_from_remote = false)
            .unwrap();
        assert!(!from_remote());
        assert_eq!(inherited(), expect(false, Source::Settings));
        let own = ProjectDefaults {
            start_from_remote: Some(true),
            ..Default::default()
        };
        engine.save_project_defaults(&project.id, &own).unwrap();
        assert!(from_remote());
    }

    #[test]
    fn a_project_override_beats_settings_beats_perihelion_json() {
        let (tmp, engine, project) = project();
        let root = tmp.path().join("app");
        let resolved = |engine: &Engine| engine.new_worktree(&project.id).unwrap();
        let expect = |value, source| Resolved { value, source };
        assert_eq!(resolved(&engine), expect(true, Source::BuiltIn));
        write(
            &root,
            "perihelion.json",
            r#"{"defaultThreadEnvMode":"local"}"#,
        );
        assert_eq!(resolved(&engine), expect(false, Source::ProjectFile));
        assert_eq!(
            engine.default_isolation(&project.id),
            Isolation::ProjectRoot
        );
        let mut settings = engine.settings().unwrap();
        settings.default_worktree = Some(true);
        engine.save_settings(&settings).unwrap();
        assert_eq!(resolved(&engine), expect(true, Source::Settings));
        let defaults = ProjectDefaults {
            new_worktree: Some(false),
            ..Default::default()
        };
        engine
            .save_project_defaults(&project.id, &defaults)
            .unwrap();
        assert_eq!(resolved(&engine), expect(false, Source::Project));
    }

    #[test]
    fn only_local_saved_before_counts_as_a_choice() {
        let (_tmp, engine, _) = project();
        for (saved, expected) in [("false", Some(false)), ("true", None)] {
            let raw = format!(r#"{{"default_worktree":{saved}}}"#);
            engine.store().set_setting("app_settings", &raw).unwrap();
            assert_eq!(engine.settings().unwrap().default_worktree, expected);
        }
    }

    #[test]
    fn perihelion_json_sparse_patterns_apply_to_new_worktrees() {
        let (tmp, engine, project) = project();
        let root = tmp.path().join("app");
        write(&root, "sparse", "/src/\n/perihelion.json\n");
        write(
            &root,
            "perihelion.json",
            r#"{"worktreeSparsePatternsPath":"sparse"}"#,
        );
        commit(&root);
        let dir = thread_dir(&engine, &project);
        assert!(dir.join("src/a").exists() && !dir.join("docs/b").exists());
        // Committed when the app was called Tempa.
        git(&root, &["mv", "perihelion.json", "tempa.json"]);
        commit(&root);
        assert!(!thread_dir(&engine, &project).join("docs/b").exists());

        for path in ["missing", "../app/sparse"] {
            let config = format!(r#"{{"worktreeSparsePatternsPath":"{path}"}}"#);
            write(&root, "perihelion.json", &config);
            commit(&root);
            let error = engine
                .create_thread(&project.id, "no", Isolation::Worktree)
                .unwrap_err();
            assert!(error.to_string().contains("sparse-checkout"), "{error}");
        }
    }

    #[test]
    fn a_submodule_that_fails_is_told_and_the_worktree_stays() {
        let (tmp, engine, project) = project();
        let root = tmp.path().join("app");
        let lib = tmp.path().join("lib");
        repo(&lib);
        git(
            &root,
            &["submodule", "add", "-q", lib.to_str().unwrap(), "lib"],
        );
        commit(&root);
        // Git refuses to clone over the file protocol by itself.
        let dir = thread_dir(&engine, &project);
        assert!(dir.join("src/a").exists());
        let warning = engine.take_worktree_warning(&dir).unwrap();
        assert!(warning.contains("submodule"), "{warning}");
        assert_eq!(engine.take_worktree_warning(&dir), None);

        let mut settings = engine.settings().unwrap();
        settings.worktree_submodules = Some(Submodules::None);
        engine.save_settings(&settings).unwrap();
        let dir = thread_dir(&engine, &project);
        assert_eq!(engine.take_worktree_warning(&dir), None);
    }

    #[test]
    fn a_chosen_location_holds_new_worktrees_and_refuses_bad_folders() {
        let (tmp, engine, project) = project();
        let chosen = tmp.path().join("trees");
        std::fs::create_dir_all(chosen.join("mine/own")).unwrap();
        let old = thread_dir(&engine, &project);
        let data = engine.data_dir().to_path_buf();
        for bad in [
            "relative",
            "/",
            data.join("screenshots").to_str().unwrap(),
            tmp.path().join("app/sub").to_str().unwrap(),
            tmp.path().join("app/.git").to_str().unwrap(),
        ] {
            assert!(engine.check_worktrees_dir(bad).is_err(), "{bad}");
        }
        let mut settings = engine.settings().unwrap();
        settings.worktrees_dir = chosen.to_string_lossy().into_owned();
        engine.save_settings(&settings).unwrap();
        let new = thread_dir(&engine, &project);
        assert!(new.starts_with(canonical(&chosen)), "{}", new.display());
        assert!(old.exists());
        // Both are Perihelion's; the folder that was already there is not.
        let made: Vec<PathBuf> = engine
            .made_worktrees()
            .iter()
            .map(|d| canonical(d))
            .collect();
        assert!(made.contains(&canonical(&new)) && made.contains(&canonical(&old)));
        assert!(!made.contains(&canonical(&chosen.join("mine/own"))));
        // One marked when the app was called Tempa, and one with another mark.
        let git = perihelion_git::git_dir(&new).unwrap();
        std::fs::rename(git.join(ID_FILE), git.join(OLD_ID_FILE)).unwrap();
        assert!(engine.is_made_worktree(&new));
        std::fs::write(git.join(OLD_ID_FILE), "another").unwrap();
        assert!(!engine.is_made_worktree(&new));
    }

    #[test]
    fn a_submodule_server_that_never_answers_can_be_stopped() {
        let (tmp, engine, project) = project();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("git://{}/x", server.local_addr().unwrap());
        let root = tmp.path().join("app");
        write(
            &root,
            ".gitmodules",
            &format!("[submodule \"sub\"]\n\tpath = sub\n\turl = {url}\n"),
        );
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .status()
                .unwrap();
            assert!(ok.success(), "{args:?}");
        };
        let link = format!("160000,{},sub", "1".repeat(40));
        git(&["update-index", "--add", "--cacheinfo", &link]);
        git(&["add", ".gitmodules"]);
        git(&["commit", "-q", "-m", "submodule"]);

        let worker = engine.clone();
        let id = project.id.clone();
        let making =
            std::thread::spawn(move || worker.create_thread(&id, "t", Isolation::Worktree));
        // Git has reached the server, which says nothing.
        let _held = server.accept().unwrap();
        assert!(engine.submodules_running());
        engine.stop_submodule_checkouts();
        let thread = making.join().unwrap().unwrap();
        assert!(!engine.submodules_running());
        let dir = PathBuf::from(thread.worktree_path.unwrap());
        assert!(engine.take_worktree_warning(&dir).is_some());
    }
}

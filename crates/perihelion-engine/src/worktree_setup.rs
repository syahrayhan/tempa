//! Making a fresh worktree usable: per-project setup and run scripts, copying
//! git-ignored files (such as `.env`) from the main checkout, and a block of
//! ports reserved for each working directory so several worktrees can run
//! their dev servers at the same time.
//!
//! The configuration lives in `perihelion.json` at the project root, so it can be
//! committed and shared:
//!
//! ```json
//! {
//!   "scripts": {
//!     "setup": "npm install",
//!     "run": "PORT=$PERIHELION_PORT npm run dev",
//!     "check": "npm test"
//!   },
//!   "copyFiles": [".env*", "apps/web/.env.local"],
//!   "previewUrl": "http://localhost:$PERIHELION_PORT"
//! }
//! ```
//!
//! `scripts` may also be a list of actions, as `t3.json` has it, which Settings
//! offers to import; `iconPath` names a picture for the project.
//!
//! Scripts run through the user's login shell in the thread's working
//! directory with the variables of [`Engine::worktree_env`].

use std::collections::BTreeMap;
use std::io::Read;
use std::net::TcpListener;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use async_channel::Receiver;
use perihelion_acp::{AgentConnection, AgentEvent, ClientOptions};
use perihelion_core::{Thread, ThreadId};
use serde::{Deserialize, Serialize};

use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::layout::WorktreeLayout;
use crate::project_actions::{ProjectAction, read_actions};
use crate::settings::RuntimeMode;

/// Name of the per-project configuration file at the project root.
pub const PROJECT_CONFIG_FILE: &str = "perihelion.json";
/// Its name when the app was called Tempa, see [`ProjectConfig::file_name`].
pub(crate) const OLD_PROJECT_CONFIG_FILE: &str = "tempa.json";

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// First port handed out to a working directory.
const PORT_BASE: u16 = 50_000;
/// Ports reserved per working directory: `PERIHELION_PORT` up to
/// `PERIHELION_PORT + PORT_BLOCK - 1`.
pub const PORT_BLOCK: u16 = 10;
/// Number of blocks available, which bounds the range to `50000..60000`.
const PORT_BLOCKS: u16 = 1_000;

/// `kv` key of the working directory → first port map.
const PORTS_KEY: &str = "worktree_ports";

/// Directory levels walked when a copy entry names a directory.
const MAX_COPY_DEPTH: usize = 16;

/// Serializes port allocation so two threads created at once never get the
/// same block.
static PORT_LOCK: Mutex<()> = Mutex::new(());

/// Contents of `perihelion.json`. Unknown keys are ignored so the file can grow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectConfig {
    pub scripts: ProjectScripts,
    /// Paths relative to the project root to copy into every new worktree
    /// (files or directories). The last path component may contain `*`
    /// wildcards, for example `.env*`. Existing files are never overwritten.
    pub copy_files: Vec<String>,
    /// The page the browser pane opens for a worktree, such as
    /// `http://localhost:$PERIHELION_PORT/app`. `$NAME` and `${NAME}` take the
    /// worktree's variables. Without it the pane follows the address the
    /// run script prints, then `http://localhost:$PERIHELION_PORT`.
    pub preview_url: Option<String>,
    /// Folders, relative to the project root, whose repositories are not
    /// linked by themselves.
    pub ignore_repositories: Vec<String>,
    /// Where new threads start: `local` or `worktree`.
    #[serde(deserialize_with = "crate::settings::or_default")]
    pub default_thread_env_mode: Option<crate::ThreadEnv>,
    /// How new worktrees fill submodules: `recursive`, `top-level` or `none`.
    #[serde(deserialize_with = "crate::settings::or_default")]
    pub worktree_submodules: Option<crate::Submodules>,
    /// A file of non-cone sparse-checkout patterns, relative to the project
    /// root and committed with it.
    pub worktree_sparse_patterns_path: Option<String>,
    /// The project's own commands to make and remove a chat's worktrees.
    #[serde(deserialize_with = "crate::settings::or_default")]
    pub worktree_layout: Option<WorktreeLayout>,
    /// A picture for the project, relative to its root.
    #[serde(deserialize_with = "crate::settings::or_default")]
    pub icon_path: Option<String>,
}

/// Shell commands of a project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProjectScripts {
    /// Runs once in a new worktree, for example to install dependencies.
    pub setup: Option<String>,
    /// Starts the project, for example a dev server, from the Run button.
    pub run: Option<String>,
    /// Checks the work, for example the tests, after a turn that changed
    /// files and in goal mode.
    pub check: Option<String>,
    /// The list form: actions to import, none of which runs from here.
    #[serde(skip)]
    pub actions: Vec<ProjectAction>,
    /// The entries of the list that were left out, and why.
    #[serde(skip)]
    pub problems: Vec<String>,
}

/// `scripts` is an object with `setup`, `run` and `check`, or T3 Code's list.
impl<'de> Deserialize<'de> for ProjectScripts {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Named {
            setup: Option<String>,
            run: Option<String>,
            check: Option<String>,
        }
        Ok(match serde_json::Value::deserialize(from)? {
            serde_json::Value::Array(list) => {
                let (actions, problems) = read_actions(list);
                Self {
                    actions,
                    problems,
                    ..Self::default()
                }
            }
            object => {
                let Named { setup, run, check } =
                    serde_json::from_value(object).map_err(serde::de::Error::custom)?;
                Self {
                    setup,
                    run,
                    check,
                    ..Self::default()
                }
            }
        })
    }
}

/// Everything the UI needs to run a thread's scripts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeScripts {
    /// The setup script, when configured and not blank.
    pub setup: Option<String>,
    /// The run script, when configured and not blank.
    pub run: Option<String>,
    /// The check script, when configured and not blank.
    pub check: Option<String>,
    /// Variables to add to the environment of scripts and shells.
    pub env: Vec<(String, String)>,
    /// `previewUrl` from `perihelion.json` with the variables filled in.
    pub preview_url: Option<String>,
    /// The `worktreeLayout` commands, which run only once allowed.
    pub layout: Option<WorktreeLayout>,
    /// Problem reading `perihelion.json`, shown to the user instead of failing.
    pub config_error: Option<String>,
    /// Whether the user allowed these scripts to run by themselves (the
    /// setup script on a new worktree, the check after a turn). True when
    /// there is no setup or check script. A script that changed since it was
    /// allowed needs allowing again; see [`Engine::trust_project_scripts`].
    pub trusted: bool,
    /// What the user allows: a fingerprint of the scripts as they are now.
    pub fingerprint: String,
    /// The name of the file they are in, or belong in.
    pub file: &'static str,
}

impl WorktreeScripts {
    /// Whether there is a script Perihelion would run without being asked.
    pub fn runs_by_itself(&self) -> bool {
        self.setup.is_some() || self.check.is_some() || self.layout.is_some()
    }
}

/// What stands for the scripts a project runs, so a change asks again: their
/// whole text, since an approval is of exactly these strings and a short hash
/// can be made to collide.
fn scripts_fingerprint(
    setup: &Option<String>,
    run: &Option<String>,
    check: &Option<String>,
    layout: &Option<WorktreeLayout>,
) -> String {
    let (create, remove) = match layout {
        Some(layout) => (&layout.create, &layout.remove),
        None => (&None, &None),
    };
    serde_json::to_string(&[setup, run, check, create, remove]).unwrap_or_default()
}

pub(crate) fn trust_key(project_id: &perihelion_core::ProjectId) -> String {
    format!("trusted_scripts:{project_id}")
}

impl ProjectConfig {
    /// The `worktreeLayout` it declares; without a `create` command there is
    /// none.
    pub(crate) fn layout(&self) -> Option<WorktreeLayout> {
        let layout = self.worktree_layout.as_ref()?;
        Some(WorktreeLayout {
            create: Some(non_blank(&layout.create)?),
            remove: non_blank(&layout.remove),
        })
    }

    /// What the user allows, see [`WorktreeScripts::fingerprint`].
    pub(crate) fn fingerprint(&self) -> String {
        scripts_fingerprint(
            &non_blank(&self.scripts.setup),
            &non_blank(&self.scripts.run),
            &non_blank(&self.scripts.check),
            &self.layout(),
        )
    }

    /// Reads `perihelion.json` from `root`. A missing file is an empty config.
    /// The file comes from the repository, so only a regular file of a sane
    /// size is read: never through a link, which could name anything.
    pub fn load(root: &Path) -> Result<Self> {
        let name = Self::file_name(root);
        let path = root.join(name);
        let reading = |e| Error::io(format!("reading {}", path.display()), e);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(reading(e)),
        };
        if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
            return Err(Error::Invalid(format!(
                "{name} must be a file of at most 1 MiB, not a link."
            )));
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        // The file can be replaced with a link or a pipe after the look above.
        #[cfg(unix)]
        {
            use rustix::fs::OFlags;
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
        }
        let mut raw = String::new();
        options
            .open(&path)
            .and_then(|file| file.take(MAX_CONFIG_BYTES).read_to_string(&mut raw))
            .map_err(reading)?;
        serde_json::from_str(&raw).map_err(|e| Error::Invalid(format!("{name} is not valid: {e}")))
    }

    /// The file `root` is configured by. A `tempa.json`, from when the app was called Tempa,
    /// counts as long as there is no new one.
    pub(crate) fn file_name(root: &Path) -> &'static str {
        let there = |name| std::fs::symlink_metadata(root.join(name)).is_ok();
        if !there(PROJECT_CONFIG_FILE) && there(OLD_PROJECT_CONFIG_FILE) {
            OLD_PROJECT_CONFIG_FILE
        } else {
            PROJECT_CONFIG_FILE
        }
    }
}

/// `Some(trimmed)` for a non-blank script.
fn non_blank(script: &Option<String>) -> Option<String> {
    script
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl Engine {
    /// The setup and run scripts of `thread`'s project and the environment
    /// to run them with. An unreadable `perihelion.json` yields no scripts and a
    /// [`WorktreeScripts::config_error`].
    pub fn worktree_scripts(&self, thread: &Thread) -> Result<WorktreeScripts> {
        let project = self.project_of(&thread.project_id)?;
        let env = self.worktree_env(thread)?;
        let root = Path::new(&project.root_path);
        let file = ProjectConfig::file_name(root);
        Ok(match ProjectConfig::load(root) {
            Ok(config) => {
                let setup = non_blank(&config.scripts.setup);
                let run = non_blank(&config.scripts.run);
                let check = non_blank(&config.scripts.check);
                let layout = config.layout();
                let fingerprint = config.fingerprint();
                let trusted = (setup.is_none() && check.is_none() && layout.is_none())
                    || self.scripts_allowed(&project.id, &fingerprint)?;
                WorktreeScripts {
                    setup,
                    run,
                    check,
                    layout,
                    preview_url: non_blank(&config.preview_url)
                        .map(|url| crate::preview::expand_vars(&url, &env)),
                    env,
                    config_error: None,
                    trusted,
                    fingerprint,
                    file,
                }
            }
            Err(error) => WorktreeScripts {
                env,
                file,
                config_error: Some(error.to_string()),
                trusted: true,
                ..WorktreeScripts::default()
            },
        })
    }

    /// Whether the user allowed exactly the scripts `fingerprint` is of.
    pub(crate) fn scripts_allowed(
        &self,
        project_id: &perihelion_core::ProjectId,
        fingerprint: &str,
    ) -> Result<bool> {
        let allowed = self.inner.store.get_setting(&trust_key(project_id))?;
        Ok(allowed.as_deref() == Some(fingerprint))
    }

    /// Lets the scripts with `fingerprint` (from
    /// [`WorktreeScripts::fingerprint`]) in `project_id`'s `perihelion.json` run by
    /// themselves: the setup script on new worktrees and the check after
    /// turns. Editing the scripts later asks again.
    pub fn trust_project_scripts(
        &self,
        project_id: &perihelion_core::ProjectId,
        fingerprint: &str,
    ) -> Result<()> {
        self.inner
            .store
            .set_setting(&trust_key(project_id), fingerprint)?;
        Ok(())
    }

    /// Variables describing `thread`'s working directory, for its scripts
    /// and terminals:
    ///
    /// - `PERIHELION_PORT`: first of [`PORT_BLOCK`] ports reserved for the
    ///   working directory, stable across restarts.
    /// - `PERIHELION_ROOT_PATH`: the project's main checkout.
    /// - `PERIHELION_WORKSPACE_PATH`: the thread's working directory.
    /// - `PERIHELION_WORKSPACE_NAME`: that directory's name.
    /// - `PERIHELION_BRANCH`: the thread's branch, when it has one.
    ///
    /// Each also under `TEMPA_`, for scripts from when the app was called Tempa.
    pub fn worktree_env(&self, thread: &Thread) -> Result<Vec<(String, String)>> {
        let thread = &*self.folder_owner(thread)?;
        let project = self.project_of(&thread.project_id)?;
        let workdir = self.workdir(thread)?;
        let port = self.workdir_port(&workdir)?;
        let name = workdir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut env = vec![
            ("PERIHELION_PORT".to_owned(), port.to_string()),
            ("PERIHELION_ROOT_PATH".to_owned(), project.root_path.clone()),
            (
                "PERIHELION_WORKSPACE_PATH".to_owned(),
                workdir.to_string_lossy().into_owned(),
            ),
            ("PERIHELION_WORKSPACE_NAME".to_owned(), name),
        ];
        if let Some(branch) = &thread.branch {
            env.push(("PERIHELION_BRANCH".to_owned(), branch.clone()));
        }
        let old: Vec<_> = env
            .iter()
            .map(|(name, value)| (name.replacen("PERIHELION", "TEMPA", 1), value.clone()))
            .collect();
        env.extend(old);
        Ok(env)
    }

    /// Starts `choice` in `workdir` for `thread_id`, like [`Engine::connect`],
    /// with the thread's [`Engine::worktree_env`] added to the agent's
    /// environment so commands it runs see `PERIHELION_PORT` and the rest. The
    /// provider's own variables win over these. When the variables cannot
    /// be worked out the agent starts without them.
    pub fn connect_thread(
        &self,
        thread_id: &ThreadId,
        choice: &AgentChoice,
        workdir: &Path,
    ) -> Result<(AgentConnection, Receiver<AgentEvent>)> {
        self.check_agent_on(thread_id, choice)?;
        let thread = self.thread_of(thread_id);
        // The project's other repositories are open to the agent's file
        // requests too.
        let options = ClientOptions {
            assistant_images: true,
            // Subagents report as sessions of their own, shown read-only.
            subagents: true,
            prompt_suggestions: self.settings().is_ok_and(|s| s.suggest_next_prompt),
            asks_first: choice.provider == "opencode"
                && self.chat_runtime_mode(thread_id) != RuntimeMode::FullAccess,
            extra_roots: thread
                .as_ref()
                .ok()
                .and_then(|thread| self.thread_repos(thread).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|repo| repo.path)
                .collect(),
            ..ClientOptions::default()
        };
        let project = thread.as_ref().ok().map(|thread| thread.project_id.clone());
        let env = thread.and_then(|thread| self.worktree_env(&thread));
        match env {
            Ok(env) => self.connect_with(
                &with_env(choice, env),
                workdir,
                options,
                true,
                project.as_ref(),
                Some(thread_id),
            ),
            Err(error) => {
                log::warn!("starting the agent without PERIHELION_* variables: {error}");
                self.connect_with(
                    choice,
                    workdir,
                    options,
                    true,
                    project.as_ref(),
                    Some(thread_id),
                )
            }
        }
    }

    /// Prepares a worktree just created for `project_root`: copies the
    /// configured git-ignored files and reserves its ports. Problems are
    /// logged; a worktree is still usable without them.
    pub(crate) fn prepare_new_worktree(&self, project_root: &Path, worktree: &Path) {
        match ProjectConfig::load(project_root) {
            Ok(config) if !config.copy_files.is_empty() => {
                let copied = copy_into_worktree(project_root, worktree, &config.copy_files);
                if !copied.is_empty() {
                    log::info!(
                        "copied {} file(s) into {}",
                        copied.len(),
                        worktree.display()
                    );
                }
            }
            Ok(_) => {}
            Err(error) => log::warn!("{error}"),
        }
        if let Err(error) = self.workdir_port(worktree) {
            log::warn!("reserving ports for {}: {error}", worktree.display());
        }
    }

    /// The first port reserved for `workdir`, reserving a free block when
    /// it has none. Blocks of directories that no longer exist are released.
    pub fn workdir_port(&self, workdir: &Path) -> Result<u16> {
        let _guard = PORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key = workdir.to_string_lossy().into_owned();
        let store = &self.inner.store;
        let mut ports: BTreeMap<String, u16> = store
            .get_setting(PORTS_KEY)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        if let Some(port) = ports.get(&key) {
            return Ok(*port);
        }
        ports.retain(|path, _| Path::new(path).exists());
        let port = free_port_block(&ports.values().copied().collect::<Vec<_>>())
            .ok_or_else(|| Error::Invalid("no free port block left for the worktree".into()))?;
        ports.insert(key, port);
        let json = serde_json::to_string(&ports)
            .map_err(|e| Error::Invalid(format!("serializing worktree ports: {e}")))?;
        store.set_setting(PORTS_KEY, &json)?;
        Ok(port)
    }
}

/// `choice` with `env` placed before the launch's own variables, so a
/// provider setting of the same name still wins.
pub(crate) fn with_env(choice: &AgentChoice, env: Vec<(String, String)>) -> AgentChoice {
    let mut choice = choice.clone();
    let own = std::mem::take(&mut choice.launch.env);
    let mut merged: Vec<(String, String)> = env
        .into_iter()
        .filter(|(key, _)| !own.iter().any(|(k, _)| k == key))
        .collect();
    merged.extend(own);
    choice.launch.env = merged;
    choice
}

/// The lowest block start that is not in `taken` and whose first port can
/// be bound right now.
fn free_port_block(taken: &[u16]) -> Option<u16> {
    (0..PORT_BLOCKS)
        .map(|i| PORT_BASE + i * PORT_BLOCK)
        .find(|port| !taken.contains(port) && TcpListener::bind(("127.0.0.1", *port)).is_ok())
}

/// Copies every entry of `patterns` from `root` into `worktree`, keeping
/// relative paths. Returns the destination paths written. Entries that are
/// absolute or leave the root are ignored, existing destination files are
/// kept, and `.git` is never touched.
pub fn copy_into_worktree(root: &Path, worktree: &Path, patterns: &[String]) -> Vec<PathBuf> {
    let mut copied = Vec::new();
    for pattern in patterns {
        let Some(relative) = safe_relative(pattern) else {
            log::warn!("ignoring copy entry {pattern:?}: must be a path inside the project");
            continue;
        };
        for source_rel in expand(root, &relative) {
            let source = root.join(&source_rel);
            let target = worktree.join(&source_rel);
            if let Err(error) = copy_entry(&source, &target, 0, &mut copied) {
                log::warn!("copying {}: {error}", source.display());
            }
        }
    }
    copied
}

/// `pattern` as a relative path with only normal components, or `None`.
fn safe_relative(pattern: &str) -> Option<PathBuf> {
    let path = Path::new(pattern.trim());
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) if part != ".git" => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The relative paths under `root` that `relative` names. Only the last
/// component may hold `*` wildcards.
fn expand(root: &Path, relative: &Path) -> Vec<PathBuf> {
    let Some(name) = relative.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    if !name.contains('*') {
        return if root.join(relative).exists() {
            vec![relative.to_path_buf()]
        } else {
            Vec::new()
        };
    }
    let parent = relative.parent().unwrap_or(Path::new(""));
    let Ok(entries) = std::fs::read_dir(root.join(parent)) else {
        return Vec::new();
    };
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|candidate| candidate != ".git" && wildcard_match(name, candidate))
        .map(|candidate| parent.join(candidate))
        .collect();
    matches.sort();
    matches
}

/// Whether `text` matches `pattern`, where `*` stands for any run of
/// characters (including none).
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let tail: Vec<&str> = parts.collect();
    let Some((last, middle)) = tail.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Copies a file, or a directory recursively, without overwriting.
fn copy_entry(
    source: &Path,
    target: &Path,
    depth: usize,
    copied: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    let meta = std::fs::metadata(source)?;
    if meta.is_dir() {
        if depth >= MAX_COPY_DEPTH {
            return Ok(());
        }
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            if entry.file_name() == ".git" {
                continue;
            }
            copy_entry(
                &entry.path(),
                &target.join(entry.file_name()),
                depth + 1,
                copied,
            )?;
        }
        return Ok(());
    }
    if std::fs::symlink_metadata(target).is_ok() {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(source, target)?;
    copied.push(target.to_path_buf());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Isolation;

    #[test]
    fn wildcards_match_like_a_shell() {
        assert!(wildcard_match(".env*", ".env"));
        assert!(wildcard_match(".env*", ".env.local"));
        assert!(!wildcard_match(".env*", "env"));
        assert!(wildcard_match("*.local.json", "app.local.json"));
        assert!(!wildcard_match("*.local.json", "app.json"));
        assert!(wildcard_match("a*b*c", "aXbYc"));
        assert!(!wildcard_match("a*b*c", "aXcYb"));
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("ab*ab", "abab"));
        assert!(!wildcard_match("ab*ab", "aba"));
    }

    #[test]
    fn unsafe_copy_entries_are_rejected() {
        assert_eq!(safe_relative(".env"), Some(PathBuf::from(".env")));
        assert_eq!(safe_relative("./a/b"), Some(PathBuf::from("a/b")));
        assert_eq!(safe_relative("../secret"), None);
        assert_eq!(safe_relative("a/../../b"), None);
        assert_eq!(safe_relative("/etc/passwd"), None);
        assert_eq!(safe_relative(".git/config"), None);
        assert_eq!(safe_relative("  "), None);
    }

    #[test]
    fn copies_files_and_directories_without_overwriting() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(root.join("apps/web")).unwrap();
        std::fs::create_dir_all(root.join("certs/dev")).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(root.join(".env"), "A=1").unwrap();
        std::fs::write(root.join(".env.local"), "B=2").unwrap();
        std::fs::write(root.join("apps/web/.env.local"), "C=3").unwrap();
        std::fs::write(root.join("certs/dev/key.pem"), "key").unwrap();
        std::fs::write(wt.join(".env.local"), "kept").unwrap();

        let patterns =
            [".env*", "apps/web/.env.local", "certs", "missing", "../x"].map(str::to_owned);
        let copied = copy_into_worktree(&root, &wt, &patterns);

        assert_eq!(std::fs::read_to_string(wt.join(".env")).unwrap(), "A=1");
        assert_eq!(
            std::fs::read_to_string(wt.join(".env.local")).unwrap(),
            "kept"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("apps/web/.env.local")).unwrap(),
            "C=3"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("certs/dev/key.pem")).unwrap(),
            "key"
        );
        assert_eq!(copied.len(), 3);
    }

    #[test]
    fn config_reads_scripts_and_tolerates_missing_file() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            ProjectConfig::load(tmp.path()).unwrap(),
            ProjectConfig::default()
        );
        std::fs::write(
            tmp.path().join(PROJECT_CONFIG_FILE),
            r#"{"scripts":{"setup":"npm ci","run":"npm run dev"},"copyFiles":[".env"],"later":1}"#,
        )
        .unwrap();
        let config = ProjectConfig::load(tmp.path()).unwrap();
        assert_eq!(config.scripts.setup.as_deref(), Some("npm ci"));
        assert_eq!(config.scripts.run.as_deref(), Some("npm run dev"));
        assert_eq!(config.copy_files, vec![".env".to_owned()]);

        // One from when the app was called Tempa counts only alone.
        let old = tmp.path().join(OLD_PROJECT_CONFIG_FILE);
        std::fs::write(&old, r#"{"scripts":{"run":"old"}}"#).unwrap();
        assert_eq!(ProjectConfig::load(tmp.path()).unwrap(), config);

        std::fs::write(tmp.path().join(PROJECT_CONFIG_FILE), "{ nope").unwrap();
        assert!(ProjectConfig::load(tmp.path()).is_err());
        std::fs::remove_file(tmp.path().join(PROJECT_CONFIG_FILE)).unwrap();
        let config = ProjectConfig::load(tmp.path()).unwrap();
        assert_eq!(config.scripts.run.as_deref(), Some("old"));
        std::fs::write(&old, "{ nope").unwrap();
        let error = ProjectConfig::load(tmp.path()).unwrap_err().to_string();
        assert!(error.contains("tempa.json"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn perihelion_json_is_never_read_through_a_link_or_without_end() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROJECT_CONFIG_FILE);
        let elsewhere = tmp.path().join("elsewhere.json");
        std::fs::write(&elsewhere, r#"{"copyFiles":[".env"]}"#).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        assert!(ProjectConfig::load(tmp.path()).is_err());
        std::fs::remove_file(&path).unwrap();
        let huge = format!("{{}}{}", " ".repeat(MAX_CONFIG_BYTES as usize));
        std::fs::write(&path, huge).unwrap();
        assert!(ProjectConfig::load(tmp.path()).is_err());
    }

    fn demo() -> (tempfile::TempDir, Engine, perihelion_core::Project) {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine
            .create_demo_project(&tmp.path().join("demo"))
            .unwrap();
        (tmp, engine, project)
    }

    #[test]
    fn new_worktree_gets_copied_files_scripts_and_its_own_port() {
        let (_tmp, engine, project) = demo();
        let root = Path::new(&project.root_path);
        std::fs::write(root.join(".env"), "SECRET=1").unwrap();
        std::fs::write(
            root.join(PROJECT_CONFIG_FILE),
            r#"{"scripts":{"setup":" make deps ","run":""},"copyFiles":[".env"]}"#,
        )
        .unwrap();

        let a = engine
            .create_thread(&project.id, "a", Isolation::Worktree)
            .unwrap();
        let b = engine
            .create_thread(&project.id, "b", Isolation::Worktree)
            .unwrap();
        let a_dir = PathBuf::from(a.worktree_path.clone().unwrap());
        assert_eq!(
            std::fs::read_to_string(a_dir.join(".env")).unwrap(),
            "SECRET=1"
        );

        let scripts = engine.worktree_scripts(&a).unwrap();
        assert_eq!(scripts.setup.as_deref(), Some("make deps"));
        assert_eq!(scripts.run, None);
        assert_eq!(scripts.config_error, None);
        let var = |env: &[(String, String)], key: &str| {
            env.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(
            var(&scripts.env, "PERIHELION_WORKSPACE_PATH"),
            a_dir.to_string_lossy()
        );
        assert_eq!(var(&scripts.env, "PERIHELION_ROOT_PATH"), project.root_path);
        assert_eq!(
            var(&scripts.env, "PERIHELION_BRANCH"),
            a.branch.clone().unwrap()
        );

        // A script from when the app was called Tempa asks by the old names.
        assert_eq!(
            var(&scripts.env, "TEMPA_PORT"),
            var(&scripts.env, "PERIHELION_PORT")
        );
        let port_a: u16 = var(&scripts.env, "PERIHELION_PORT").parse().unwrap();
        let port_b: u16 = var(&engine.worktree_env(&b).unwrap(), "PERIHELION_PORT")
            .parse()
            .unwrap();
        assert_ne!(port_a, port_b);
        assert!(port_a.abs_diff(port_b) >= PORT_BLOCK);
        // Stable across calls.
        assert_eq!(engine.workdir_port(&a_dir).unwrap(), port_a);
    }

    #[test]
    fn released_port_blocks_are_reused() {
        let (tmp, engine, _project) = demo();
        let gone = tmp.path().join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        engine.workdir_port(&gone).unwrap();
        std::fs::remove_dir_all(&gone).unwrap();
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        engine.workdir_port(&other).unwrap();
        // The gone directory's block is no longer held. Which block `other`
        // gets depends on what else on the machine is listening, so the
        // test checks the bookkeeping, not the port number.
        let raw = engine.store().get_setting(PORTS_KEY).unwrap().unwrap();
        let ports: BTreeMap<String, u16> = serde_json::from_str(&raw).unwrap();
        assert!(!ports.contains_key(gone.to_string_lossy().as_ref()));
        assert_eq!(ports.len(), 1);
    }

    #[test]
    fn agent_env_adds_worktree_variables_without_overriding_the_provider() {
        let (_tmp, engine, project) = demo();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::Worktree)
            .unwrap();
        let mut choice = engine.agents().into_iter().next().expect("an agent");
        choice
            .launch
            .env
            .push(("PERIHELION_BRANCH".to_owned(), "provider-wins".to_owned()));
        let env = engine.worktree_env(&thread).unwrap();
        let merged = with_env(&choice, env.clone()).launch.env;
        let get = |key: &str| {
            merged
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>()
        };
        let port = env.iter().find(|(k, _)| k == "PERIHELION_PORT").unwrap();
        assert_eq!(get("PERIHELION_PORT"), vec![port.1.as_str()]);
        assert_eq!(get("PERIHELION_BRANCH"), vec!["provider-wins"]);
        assert_eq!(get("PERIHELION_WORKSPACE_PATH").len(), 1);
    }

    #[test]
    fn broken_config_is_reported_not_fatal() {
        let (_tmp, engine, project) = demo();
        std::fs::write(
            Path::new(&project.root_path).join(PROJECT_CONFIG_FILE),
            "not json",
        )
        .unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::Worktree)
            .unwrap();
        let scripts = engine.worktree_scripts(&thread).unwrap();
        assert!(scripts.config_error.is_some());
        assert_eq!(scripts.setup, None);
        assert!(scripts.env.iter().any(|(k, _)| k == "PERIHELION_PORT"));
    }
}

//! The [`Engine`] handle: opening, projects, agents, change review, search.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};

use async_channel::Receiver;
use perihelion_acp::{
    AgentConnection, AgentEvent, AgentLaunch, ClientOptions, PresetModel, PresetOption,
};
use perihelion_core::{
    ItemStatus, MemoryId, Project, ProjectId, ProviderSessionId, RunStatus, Thread, ThreadId,
    ThreadStatus, now_ms,
};
use perihelion_store::{SearchHit, Store, database_path};

use crate::error::{Error, Result};
use crate::secrets::Secrets;

pub(crate) struct Inner {
    pub(crate) store: Arc<Store>,
    /// Root for data owned by the engine; worktrees live below it.
    pub(crate) data_dir: PathBuf,
    /// Whether `data_dir` is outside any repository, asked of git once.
    pub(crate) scratch_available: OnceLock<bool>,
    pub(crate) diagnostics: OnceLock<Option<crate::diagnostics::Diagnostics>>,
    /// What the processes used lately; in memory only.
    pub(crate) resources: Mutex<crate::resource_history::ResourceLog>,
    /// The chat of every [`crate::TurnRecorder`] alive: those with a turn under way.
    pub(crate) turns: Mutex<Vec<perihelion_core::ThreadId>>,
    /// Serialize account registry read-modify-write operations across cloned handles.
    pub(crate) account_writes: Mutex<()>,
    /// Serialize settings read-modify-write operations across cloned handles.
    pub(crate) settings_writes: Mutex<()>,
    /// Serialize secret-store changes with the settings that name them. Taken
    /// before `settings_writes`, never after.
    pub(crate) secret_writes: Mutex<()>,
    /// OpenRouter's public list of speech models, and when it came.
    pub(crate) speech_models: Mutex<Option<(std::time::Instant, crate::voice::SpeechCatalog)>>,
    pub(crate) account_runtime: Mutex<HashMap<String, crate::accounts::AccountRuntime>>,
    /// Per Antigravity account: whether its `agy` last said that Enterprise is
    /// a Google sign-in.
    pub(crate) enterprise_google: Mutex<HashMap<String, bool>>,
    /// Per Antigravity account: one start at a time, as each may write the
    /// settings the process reads as it starts.
    pub(crate) antigravity_starts: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// By process id, the GitHub accounts chosen when each Claude started.
    pub(crate) claude_github:
        Mutex<HashMap<u32, std::collections::BTreeMap<String, perihelion_git::HostLogins>>>,
    /// Snapshot of `(memory_id -> content fingerprint)` seen by each provider
    /// session, so a live session receives only memories created or edited
    /// after its last snapshot. Never hold this lock across file or SQLite I/O.
    pub(crate) injected_memories: Mutex<HashMap<ProviderSessionId, HashMap<MemoryId, u64>>>,
    /// Sessions that began with an agent command and so have no preamble yet.
    preamble_owed: Mutex<HashSet<ProviderSessionId>>,
    /// Where sensitive environment values are kept.
    pub(crate) onepassword: Mutex<crate::secret_provider::OnePassword>,
    pub(crate) secrets: crate::secrets::Secrets,
    pub(crate) file_icons: crate::project_meta::FileIcons,
    /// Whether `/clear` armed a fresh session, by chat, as the store has it: asked in every frame.
    pub(crate) fresh_armed: Mutex<HashMap<perihelion_core::ThreadId, bool>>,
    /// Stand-ins for the CLIs that write text, in tests.
    pub(crate) policy: OnceLock<crate::ManagedPolicy>,
    pub(crate) writer_clis: Mutex<HashMap<&'static str, PathBuf>>,
    /// Review guides being written or that failed.
    pub(crate) guides: Mutex<HashMap<String, crate::text_generation::guide::Job>>,
    pub(crate) guide_turns: crate::text_generation::guide::Turns,
    /// The name this process claims scheduled runs under, locked while it lives.
    pub(crate) task_owner: OnceLock<Option<(String, std::fs::File)>>,
    /// Titles, branch names and commit texts being written now.
    pub(crate) writing: std::sync::atomic::AtomicUsize,
    /// Whether the installed agent CLIs may write text.
    pub(crate) agent_writers: AtomicBool,
    /// How to start Perihelion's own MCP server, when the host app can run it.
    pub(crate) builtin_mcp: Mutex<Option<perihelion_acp::McpServerSpec>>,
    /// Watches on linked pull requests; in memory, so quitting ends them.
    pub(crate) watches: Mutex<crate::watch::Watches>,
    /// The chats with a linked pull request, read once until a link changes.
    pub(crate) pull_chats: Mutex<Option<(i64, HashSet<String>)>>,
    /// Made on first use: helper processes must not touch the device hub.
    pub(crate) devices: OnceLock<Arc<crate::Devices>>,
    /// The app's end of the bridge to the browser tools, while the app runs.
    pub(crate) bridge: OnceLock<crate::bridge::Bridge>,
    /// The OAuth sign-ins of the user's URL servers.
    pub(crate) sign_ins: crate::mcp_oauth::SignIns,
    /// The server processes of the gateway.
    pub(crate) gateway: crate::mcp_gateway::Running,
    pub(crate) chrome_look: crate::claude_chrome::Look,
    /// Folders a cleanup removes or a step works in right now.
    pub(crate) folders: Mutex<crate::cleanup::Folders>,
    /// Why a new worktree is not quite as asked, by folder, until it is shown.
    /// One flag per submodule checkout that runs; setting it stops it.
    pub(crate) submodule_checkouts: Mutex<Vec<Arc<AtomicBool>>>,
    pub(crate) worktree_warnings: Mutex<HashMap<std::path::PathBuf, String>>,
    /// Throwaway homes `agy` reads its limits in.
    pub(crate) agy: crate::provider_usage::AgyHomes,
}

/// The orchestration layer. Cloning is cheap (a shared handle) and the type
/// is `Send + Sync`.
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("data_dir", &self.inner.data_dir)
            .finish_non_exhaustive()
    }
}

/// Disk use reported by [`Engine::storage_stats`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageStats {
    /// Size of the database file plus its WAL and shared-memory files.
    pub db_bytes: u64,
    pub screenshots_bytes: u64,
    pub logs_bytes: u64,
    /// Total size of everything under `data_dir/worktrees`.
    pub worktrees_bytes: u64,
    /// Number of worktree directories (`worktrees/<project>/<leaf>`).
    pub worktree_count: usize,
    pub data_dir: PathBuf,
}

/// An agent the user can pick for a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChoice {
    /// Stable identifier, safe to persist.
    pub id: String,
    /// Label for menus.
    pub label: String,
    /// Provider key; a thread keeps one provider session per (provider, model).
    pub provider: String,
    /// Model name within the provider.
    pub model: String,
    /// How to start the agent.
    pub launch: AgentLaunch,
    /// Whether the launch program exists on this machine.
    pub available: bool,
    /// Whether the agent runs without network or credentials.
    pub offline: bool,
    /// Curated models advertised for this provider (dynamic ACP models may
    /// extend or replace these once a session opens).
    pub models: Vec<PresetModel>,
    /// Curated session options (effort, thought_level, agent, variant, ...).
    pub options: Vec<PresetOption>,
    /// The Perihelion account the agent runs on, for providers that only run on
    /// Perihelion's own accounts (see [`crate::is_managed_provider`]).
    pub account: Option<crate::ProviderAccount>,
    /// The provider only runs on Perihelion's own accounts and none is set up yet:
    /// [`Engine::connect`] refuses until one is added in Settings.
    pub needs_account: bool,
    /// Switched on in Settings. A choice that is off is not `available`.
    pub enabled: bool,
}

impl AgentChoice {
    /// Stable identity of the isolated login, or None for terminal/default.
    pub fn account_id(&self) -> Option<&str> {
        self.account.as_ref().map(|account| account.id.as_str())
    }

    /// Independent of how many accounts are currently visible in the menu.
    pub fn provider_scope(&self) -> String {
        perihelion_core::provider_scope(&self.provider, self.account_id())
    }

    /// Returns a copy of this choice targeting `model`.
    pub fn with_model(&self, model: impl Into<String>) -> Self {
        let mut copy = self.clone();
        copy.model = model.into();
        copy
    }
}

/// Puts the user's binary path and arguments into what `preset` starts.
pub(crate) fn apply_override(
    preset: &mut perihelion_acp::AgentPreset,
    over: Option<&crate::ProviderOverride>,
) {
    let Some(over) = over else { return };
    if let Some(bin) = over.binary_path.as_deref().map(str::trim)
        && !bin.is_empty()
    {
        // For an agent behind Perihelion's own adapter, the chosen program is
        // the agent's, not the adapter's.
        if !perihelion_acp::muse::set_program(&mut preset.launch, bin) {
            preset.launch.program = bin.to_owned();
        }
    }
    preset.launch.args.extend(over.extra_args.iter().cloned());
}

/// What a chat on a switched-off provider is told.
pub fn disabled_message(label: &str) -> String {
    format!(
        "{label} is disabled. Choose another provider or enable it in Settings → Providers before sending this message."
    )
}

/// Backend guard: committing straight to `main`, `master` or `trunk` is refused.
fn refuse_protected_branch(dir: &Path) -> Result<()> {
    let branch = perihelion_git::Repo::discover(dir)
        .ok()
        .and_then(|r| r.current_branch().ok().flatten());
    match branch {
        Some(branch) if perihelion_git::is_protected_branch(&branch) => Err(Error::Invalid(
            format!("refusing to commit directly to protected branch `{branch}`"),
        )),
        _ => Ok(()),
    }
}

impl Engine {
    /// Opens the engine on `data_dir`: creates the directory and opens (or
    /// creates) the [`database_path`] in it.
    pub fn open(data_dir: &Path) -> Result<Engine> {
        std::fs::create_dir_all(data_dir)
            .map_err(|e| Error::io(format!("creating {}", data_dir.display()), e))?;
        let store = Store::open(database_path(data_dir))?;
        let engine = Engine::with_store(store, data_dir, Secrets::for_data(data_dir));
        engine.load_managed_policy(Path::new(crate::POLICY_PATH), 0)?;
        engine.recover_interrupted_runs()?;
        if let Err(error) = engine.settle_lost_turns() {
            log::warn!("couldn't settle the messages that never started: {error}");
        }
        engine.write_chat_modes()?;
        if let Err(error) = engine.move_workflow_schedules(&crate::local_now()) {
            log::warn!("couldn't move the workflow schedules to tasks: {error}");
        }
        crate::text_generation::sweep_runs(data_dir);
        engine.sweep_kept_files();
        engine.apply_github_accounts();
        engine.apply_source_hosts();
        Ok(engine)
    }

    /// Settles turns that were still in flight when the app last closed.
    ///
    /// No agent process survives a restart, so a run recorded as running can
    /// never finish. Each one is marked interrupted and its thread returns to
    /// idle, and the latest one is remembered so it can be continued (see
    /// [`Engine::interrupted_turns`]). Returns how many threads were settled.
    ///
    /// Call this only when no turn is live, which is why [`Engine::open`]
    /// does it once at startup.
    pub fn recover_interrupted_runs(&self) -> Result<usize> {
        let store = &self.inner.store;
        let mut settled = 0;
        store.end_open_subagents(now_ms())?;
        for project in store.list_projects()? {
            for thread in store.list_threads(&project.id)? {
                if !matches!(
                    thread.status,
                    ThreadStatus::Running | ThreadStatus::NeedsApproval
                ) {
                    continue;
                }
                let awaiting_approval = thread.status == ThreadStatus::NeedsApproval;
                let now = now_ms();
                let mut latest: Option<crate::InterruptedTurn> = None;
                for run in store.list_runs(&thread.id)? {
                    if run.status == RunStatus::Running {
                        store.finish_run(&run.id, RunStatus::Interrupted, now)?;
                        let items = store.list_items(&thread.id)?;
                        let request = items
                            .iter()
                            .find(|item| {
                                item.run_id.as_ref() == Some(&run.id)
                                    && item.kind == perihelion_core::ItemKind::UserMessage
                            })
                            .map(|item| item.text.clone())
                            .unwrap_or_default();
                        let (provider, model) = store
                            .get_session(&run.session_id)?
                            .map(|session| (session.provider_scope(), session.model))
                            .unwrap_or_default();
                        if latest
                            .as_ref()
                            .is_none_or(|turn| turn.interrupted_at <= run.started_at)
                        {
                            latest = Some(crate::InterruptedTurn {
                                thread_id: thread.id.clone(),
                                run_id: run.id.clone(),
                                request,
                                provider,
                                model,
                                // When the run began, to pick the latest; set below.
                                interrupted_at: run.started_at,
                                recoveries: 0,
                                awaiting_approval,
                            });
                        }
                        // Items the dead run left streaming can never complete.
                        for item in items {
                            if item.run_id.as_ref() == Some(&run.id)
                                && item.status == ItemStatus::InProgress
                            {
                                store.update_item_text_status(
                                    &item.id,
                                    &item.text,
                                    ItemStatus::Failed,
                                )?;
                            }
                        }
                        // Say so in the chat, or a resent prompt reads as a duplicate.
                        store.insert_item(&perihelion_core::Item {
                            id: perihelion_core::ItemId::generate(),
                            thread_id: thread.id.clone(),
                            run_id: Some(run.id.clone()),
                            run_ordinal: run.ordinal,
                            session_id: Some(run.session_id.clone()),
                            kind: perihelion_core::ItemKind::RunInterruptResult,
                            text: "The run was interrupted because Perihelion closed.".to_owned(),
                            detail: None,
                            status: ItemStatus::Completed,
                            run_status: None,
                            created_at: now,
                        })?;
                    }
                }
                // A subagent cannot be continued: its parent runs it.
                if let Some(mut turn) = latest
                    && store.subagent(&thread.id)?.is_none()
                {
                    turn.interrupted_at = now;
                    turn.recoveries = self.count_recovery(&thread.id)?;
                    self.remember_interrupted_turn(&turn)?;
                }
                store.modify_thread(&thread.id, |thread| {
                    thread.status = ThreadStatus::Idle;
                    thread.updated_at = now;
                })?;
                settled += 1;
            }
        }
        Ok(settled)
    }

    /// Opens the database in `data_dir` for a helper process that runs next
    /// to the app, such as the MCP server: unlike [`Engine::open`] it leaves
    /// runs the app may still be recording alone.
    pub fn open_for_helper(data_dir: &Path) -> Result<Engine> {
        let store = Store::open(database_path(data_dir))?;
        let engine = Engine::with_store(store, data_dir, Secrets::for_data(data_dir));
        engine.load_managed_policy(Path::new(crate::POLICY_PATH), 0)?;
        Ok(engine)
    }

    /// Sets how agents start Perihelion's own MCP server (see
    /// [`crate::serve_mcp`]); `None` when the host app can't run it. Agents
    /// get it while the `share_chats_with_agents` or `agents_manage_chats`
    /// setting is on.
    pub fn set_builtin_mcp(&self, spec: Option<perihelion_acp::McpServerSpec>) {
        *self
            .inner
            .builtin_mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = spec;
    }

    /// The spec [`Engine::set_builtin_mcp`] set.
    pub fn builtin_mcp(&self) -> Option<perihelion_acp::McpServerSpec> {
        self.inner
            .builtin_mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Opens the engine on a private in-memory database. `data_dir` is only
    /// used for worktrees and is created on demand.
    pub fn in_memory(data_dir: &Path) -> Result<Engine> {
        Ok(Engine::with_store(
            Store::open_in_memory()?,
            data_dir,
            Secrets::Memory(Mutex::default()),
        ))
    }

    /// [`Engine::in_memory`] with its database in the file `db`, for a test that watches it.
    #[cfg(test)]
    pub(crate) fn on_file(data_dir: &Path, db: &Path) -> Result<Engine> {
        let secrets = Secrets::Memory(Mutex::default());
        Ok(Engine::with_store(Store::open(db)?, data_dir, secrets))
    }

    fn with_store(store: Store, data_dir: &Path, secrets: Secrets) -> Engine {
        Engine {
            inner: Arc::new(Inner {
                store: Arc::new(store),
                data_dir: data_dir.to_path_buf(),
                diagnostics: OnceLock::new(),
                resources: Default::default(),
                turns: Mutex::default(),
                account_writes: Mutex::new(()),
                settings_writes: Mutex::new(()),
                secret_writes: Mutex::new(()),
                speech_models: Mutex::default(),
                account_runtime: Mutex::default(),
                enterprise_google: Mutex::default(),
                antigravity_starts: Mutex::default(),
                claude_github: Mutex::default(),
                injected_memories: Mutex::new(HashMap::new()),
                scratch_available: OnceLock::new(),
                preamble_owed: Mutex::default(),
                onepassword: Mutex::new(match &secrets {
                    Secrets::Keychain => crate::secret_provider::OnePassword::real(),
                    Secrets::Memory(_) => Default::default(),
                }),
                secrets,
                file_icons: Default::default(),
                policy: OnceLock::new(),
                fresh_armed: Mutex::default(),
                writer_clis: Mutex::default(),
                task_owner: OnceLock::new(),
                writing: Default::default(),
                guides: Mutex::default(),
                guide_turns: Default::default(),
                agent_writers: AtomicBool::new(false),
                builtin_mcp: Mutex::new(None),
                watches: Mutex::default(),
                pull_chats: Mutex::default(),
                devices: OnceLock::new(),
                bridge: OnceLock::new(),
                sign_ins: Default::default(),
                gateway: Default::default(),
                chrome_look: Default::default(),
                folders: Mutex::default(),
                worktree_warnings: Mutex::default(),
                submodule_checkouts: Mutex::default(),
                agy: crate::provider_usage::AgyHomes::new(data_dir.join("agy-temp")),
            }),
        }
    }

    /// The memory snapshot `(id -> fingerprint)` already accounted for by `session`.
    pub(crate) fn injected_for(&self, session: &ProviderSessionId) -> HashMap<MemoryId, u64> {
        self.injected_lock()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    /// Records `(id, fingerprint)` pairs accounted for by `session`; `replace`
    /// resets the snapshot when a fresh native session starts.
    /// Notes whether `session` still has to get its context preamble, and
    /// returns whether it did before.
    pub(crate) fn set_preamble_owed(&self, session: &ProviderSessionId, owed: bool) -> bool {
        let mut sessions = self
            .inner
            .preamble_owed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = sessions.contains(session);
        if owed {
            sessions.insert(session.clone());
        } else {
            sessions.remove(session);
        }
        before
    }

    pub(crate) fn record_injected(
        &self,
        session: &ProviderSessionId,
        entries: impl IntoIterator<Item = (MemoryId, u64)>,
        replace: bool,
    ) {
        let mut injected = self.injected_lock();
        let entry = injected.entry(session.clone()).or_default();
        if replace {
            entry.clear();
        }
        entry.extend(entries);
    }

    /// Forgets `id` from every session's snapshot, so deleted notes leave the
    /// map and edited notes are guaranteed to be noticed on the next live turn.
    pub(crate) fn forget_injected(&self, id: &MemoryId) {
        for map in self.injected_lock().values_mut() {
            map.remove(id);
        }
    }

    fn injected_lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<ProviderSessionId, HashMap<MemoryId, u64>>> {
        self.inner
            .injected_memories
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The database, for read access by the UI.
    pub fn store(&self) -> &Arc<Store> {
        &self.inner.store
    }

    // ---- projects ----------------------------------------------------------

    /// Adds the directory at `path` as a project. Idempotent on the canonical
    /// root path: adding the same directory twice returns the same project.
    /// The project name is the directory name.
    pub fn add_project(&self, path: &Path) -> Result<Project> {
        let root = path
            .canonicalize()
            .map_err(|e| Error::io(format!("opening project {}", path.display()), e))?;
        if !root.is_dir() {
            return Err(Error::Invalid(format!(
                "not a directory: {}",
                root.display()
            )));
        }
        let root_path = root.to_string_lossy().into_owned();
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_path.clone());
        let project = Project {
            id: ProjectId::generate(),
            name,
            root_path,
            created_at: now_ms(),
        };
        let (project, added) = self.inner.store.find_or_insert_project(&project)?;
        if !added {
            // Adding the folder again brings an archived project back.
            self.set_project_archived(&project.id, false)?;
            return Ok(project);
        }
        // So the first chat already covers the repositories inside.
        if let Err(error) = self
            .scan_repositories(&project.id)
            .and_then(|found| self.apply_discovered(&project.id, &found))
        {
            log::warn!("couldn't look for repositories: {error}");
        }
        Ok(project)
    }

    /// All projects, oldest first.
    pub fn projects(&self) -> Result<Vec<Project>> {
        Ok(self.inner.store.list_projects()?)
    }

    /// Removes a project from Perihelion. Its threads, items and memories are
    /// deleted from the database; nothing on disk (the project directory or
    /// any thread worktree) is touched. Its own MCP servers are switched off;
    /// [`Engine::forget_project_servers`] removes them, off the UI thread.
    pub fn remove_project(&self, project_id: &ProjectId) -> Result<()> {
        // While the project is still known: what its chats half made goes.
        let mut chats = Vec::new();
        for thread in self.inner.store.list_threads(project_id)? {
            self.forget_workspace_choice(&thread)?;
            chats.push(thread.id);
        }
        if self.inner.store.delete_project(project_id)? {
            for chat in &chats {
                self.forget_answer_files(chat);
            }
            self.release_devices_of(chats);
            self.forget_project_meta(project_id)?;
            let approval = crate::worktree_setup::trust_key(project_id);
            self.inner.store.delete_setting(&approval)?;
            self.forget_project_choices(project_id)?;
            self.sweep_kept_files();
            Ok(())
        } else {
            Err(Error::not_found("project", project_id))
        }
    }

    pub(crate) fn project_of(&self, id: &ProjectId) -> Result<Project> {
        self.inner
            .store
            .get_project(id)?
            .ok_or_else(|| Error::not_found("project", id))
    }

    pub(crate) fn thread_of(&self, id: &perihelion_core::ThreadId) -> Result<Thread> {
        self.inner
            .store
            .get_thread(id)?
            .ok_or_else(|| Error::not_found("thread", id))
    }

    // ---- agents ------------------------------------------------------------

    /// The agents to choose from: first the built-in presets (including
    /// Antigravity, Claude Code, OpenCode, Codex, Gemini, Kiro, Cursor, Fx, Pi),
    /// then any user-configured custom ACP providers, then the offline demo
    /// agents built on the bundled mock.
    pub fn agents(&self) -> Vec<AgentChoice> {
        let demo = |id: &str, label: &str, model: &str| {
            let launch = perihelion_acp::mock_launch();
            AgentChoice {
                id: id.to_owned(),
                label: label.to_owned(),
                provider: id.to_owned(),
                model: model.to_owned(),
                available: perihelion_acp::is_available(&launch),
                launch,
                offline: true,
                models: vec![
                    PresetModel {
                        id: "demo-fast".to_owned(),
                        label: "Demo Fast".to_owned(),
                    },
                    PresetModel {
                        id: "demo-pro".to_owned(),
                        label: "Demo Pro".to_owned(),
                    },
                ],
                options: vec![PresetOption {
                    id: "thought_level".to_owned(),
                    label: "Thinking".to_owned(),
                    values: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
                    default: "medium".to_owned(),
                }],
                account: None,
                needs_account: false,
                enabled: true,
            }
        };
        let mut choices = vec![
            demo("perihelion-demo", "Perihelion Demo Agent", "demo"),
            demo("perihelion-demo-b", "Perihelion Demo Agent B", "demo-b"),
        ];
        let settings = self.settings().unwrap_or_default();
        choices.extend(perihelion_acp::presets().into_iter().map(|mut preset| {
            let default_model = preset
                .models
                .first()
                .map(|m| m.id.clone())
                .unwrap_or_else(|| "default".to_owned());
            // Claude Code and Antigravity run on Perihelion's own account, never on
            // the one signed in to in the user's terminal.
            let managed = crate::is_managed_provider(&preset.id);
            let account = managed
                .then(|| self.active_provider_account(&preset.id).ok().flatten())
                .flatten();
            let instance = perihelion_core::provider_scope(
                &preset.id,
                account.as_ref().map(|a| a.id.as_str()),
            );
            apply_override(&mut preset, settings.override_of(&instance));
            let account_dir = account
                .as_ref()
                .and_then(|a| crate::accounts::account_dir_in(&self.inner.data_dir, a));
            let profile = perihelion_acp::Profile {
                dir: account_dir.as_deref(),
                mode: perihelion_acp::AuthMode::OfficialCli,
            };
            perihelion_acp::isolate(&preset.id, &mut preset.launch, &profile);
            let enabled = !settings.is_off(&instance);
            AgentChoice {
                needs_account: managed && account_dir.is_none(),
                account,
                enabled,
                available: enabled && perihelion_acp::is_preset_available(&preset),
                id: preset.id.clone(),
                label: preset.label,
                provider: preset.id,
                model: default_model,
                launch: preset.launch,
                offline: false,
                models: preset.models,
                options: preset.options,
            }
        }));
        if let Ok(custom) = self.custom_providers() {
            for cfg in custom {
                if choices.iter().any(|existing| existing.id == cfg.id) {
                    continue;
                }
                let launch = cfg.to_launch();
                let default_model = cfg.default_model.clone();
                let enabled = cfg.enabled && !settings.is_off(&cfg.id);
                choices.push(AgentChoice {
                    enabled,
                    available: enabled && perihelion_acp::is_available(&launch),
                    id: cfg.id.clone(),
                    label: cfg.label,
                    provider: cfg.id,
                    model: default_model.clone(),
                    launch,
                    offline: false,
                    models: vec![PresetModel {
                        id: default_model.clone(),
                        label: default_model,
                    }],
                    options: Vec::new(),
                    account: None,
                    needs_account: false,
                });
            }
        }
        self.add_custom_models(&mut choices);
        self.drop_refused_providers(&mut choices);
        choices
    }

    /// Runnable agent choices for the chat workspace, expanding multi-account
    /// providers so every Perihelion account can be selected and run concurrently
    /// in separate chats.
    ///
    /// Managed providers with 2+ accounts emit one choice per account (with
    /// the default account first). Other providers that support isolated
    /// accounts emit their default terminal login plus one choice per added
    /// Perihelion account.
    pub fn workspace_agents(&self) -> Vec<AgentChoice> {
        let demo = |id: &str, label: &str, model: &str| {
            let launch = perihelion_acp::mock_launch();
            AgentChoice {
                id: id.to_owned(),
                label: label.to_owned(),
                provider: id.to_owned(),
                model: model.to_owned(),
                available: perihelion_acp::is_available(&launch),
                launch,
                offline: true,
                models: vec![
                    PresetModel {
                        id: "demo-fast".to_owned(),
                        label: "Demo Fast".to_owned(),
                    },
                    PresetModel {
                        id: "demo-pro".to_owned(),
                        label: "Demo Pro".to_owned(),
                    },
                ],
                options: vec![PresetOption {
                    id: "thought_level".to_owned(),
                    label: "Thinking".to_owned(),
                    values: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
                    default: "medium".to_owned(),
                }],
                account: None,
                needs_account: false,
                enabled: true,
            }
        };
        let mut choices = vec![
            demo("perihelion-demo", "Perihelion Demo Agent", "demo"),
            demo("perihelion-demo-b", "Perihelion Demo Agent B", "demo-b"),
        ];
        let settings = self.settings().unwrap_or_default();
        let pending = self.pending_supported_profiles();
        for preset in perihelion_acp::presets() {
            let default_model = preset
                .models
                .first()
                .map(|m| m.id.clone())
                .unwrap_or_else(|| "default".to_owned());
            let managed = crate::is_managed_provider(&preset.id);
            let mut accounts = if crate::supports_accounts(&preset.id) {
                self.provider_accounts(&preset.id).unwrap_or_default()
            } else {
                Vec::new()
            };

            if crate::supported_named_provider(&preset.id) {
                accounts.retain(|account| {
                    pending.as_ref().is_ok_and(|keys| {
                        !keys.contains(&perihelion_core::provider_scope(
                            &preset.id,
                            Some(&account.id),
                        ))
                    })
                });
            }
            let build_choice = |account: Option<crate::ProviderAccount>, qualified: bool| {
                let mut own = preset.clone();
                let instance = perihelion_core::provider_scope(
                    &preset.id,
                    account.as_ref().map(|a| a.id.as_str()),
                );
                apply_override(&mut own, settings.override_of(&instance));
                let enabled = !settings.is_off(&instance);
                let available = enabled && perihelion_acp::is_preset_available(&own);
                let mut launch = own.launch;
                let account_dir = account
                    .as_ref()
                    .and_then(|a| crate::accounts::account_dir_in(&self.inner.data_dir, a));
                let profile = perihelion_acp::Profile {
                    dir: account_dir.as_deref(),
                    mode: perihelion_acp::AuthMode::OfficialCli,
                };
                perihelion_acp::isolate(&preset.id, &mut launch, &profile);
                let (id, label) = match (&account, qualified) {
                    (Some(acct), true) => (
                        format!("{}@{}", preset.id, acct.id),
                        format!("{} ({})", preset.label, acct.label),
                    ),
                    _ => (preset.id.clone(), preset.label.clone()),
                };
                let label = settings.name_of(&instance).map_or(label, str::to_owned);
                AgentChoice {
                    needs_account: managed && account_dir.is_none(),
                    account,
                    available,
                    enabled,
                    id,
                    label,
                    provider: preset.id.clone(),
                    model: default_model.clone(),
                    launch,
                    offline: false,
                    models: preset.models.clone(),
                    options: preset.options.clone(),
                }
            };

            // An agent that runs on accounts offers the active one first.
            if managed
                && let Ok(Some(active)) = self.active_provider_account(&preset.id)
                && let Some(pos) = accounts.iter().position(|a| a.id == active.id)
            {
                accounts[..=pos].rotate_right(1);
            }
            for account in crate::instances(&preset.id, &accounts) {
                let qualified = account.is_some() && (!managed || accounts.len() > 1);
                choices.push(build_choice(account.cloned(), qualified));
            }
        }
        if let Ok(custom) = self.custom_providers() {
            for cfg in custom {
                if choices.iter().any(|existing| existing.id == cfg.id) {
                    continue;
                }
                let launch = cfg.to_launch();
                let default_model = cfg.default_model.clone();
                let enabled = cfg.enabled && !settings.is_off(&cfg.id);
                choices.push(AgentChoice {
                    enabled,
                    available: enabled && perihelion_acp::is_available(&launch),
                    id: cfg.id.clone(),
                    label: settings.name_of(&cfg.id).map_or(cfg.label, str::to_owned),
                    provider: cfg.id,
                    model: default_model.clone(),
                    launch,
                    offline: false,
                    models: vec![PresetModel {
                        id: default_model.clone(),
                        label: default_model,
                    }],
                    options: Vec::new(),
                    account: None,
                    needs_account: false,
                });
            }
        }
        self.add_custom_models(&mut choices);
        self.drop_refused_providers(&mut choices);
        choices
    }

    /// Starts the agent in `workdir` and runs the protocol handshake. This
    /// blocks (up to a minute), so call it off the UI thread. The caller opens
    /// a native session when the turn plan asks for one.
    pub fn connect(
        &self,
        choice: &AgentChoice,
        workdir: &Path,
    ) -> Result<(AgentConnection, Receiver<AgentEvent>)> {
        self.connect_with(choice, workdir, ClientOptions::default(), false, None, None)
    }

    /// [`Engine::connect`] with the given client capabilities, for `chat` when
    /// the agent works on one of its own. The agent of a chat (`for_chat`, also
    /// a side chat) gets the GitHub login chosen for the repository it works in.
    pub(crate) fn connect_with(
        &self,
        choice: &AgentChoice,
        workdir: &Path,
        mut options: ClientOptions,
        for_chat: bool,
        project: Option<&ProjectId>,
        chat: Option<&ThreadId>,
    ) -> Result<(AgentConnection, Receiver<AgentEvent>)> {
        use crate::diagnostics::{Operation, Outcome};
        let watch = self.diagnostic_start();
        let result = (|| {
            if !self.policy_allows_provider(&choice.provider) {
                return Err(self.refused_by_policy(&choice.label));
            }
            self.ensure_current_account(choice)?;
            // Read now: the choice may be older than the switch.
            let off = self.settings()?.is_off(&choice.provider_scope())
                && !project.is_some_and(|p| self.project_agents_on(p).contains(&choice.provider));
            if off || !choice.enabled {
                return Err(Error::Invalid(disabled_message(&choice.label)));
            }
            if choice.needs_account {
                return Err(Error::Invalid(format!(
                    "{} runs on its own Perihelion account. Add and sign in to one in Settings → Providers.",
                    choice.label
                )));
            }
            let use_profile = self.use_agent_profile(choice)?;
            let mut launch = self.validated_account_launch(choice)?;
            // Added here so secret values never sit in an `AgentChoice`.
            self.apply_provider_env(choice, &mut launch)?;
            if let Some(chat) = chat {
                self.offer_claude_in_chrome(chat, &mut launch, &|name| std::env::var(name).ok());
            }
            if options.asks_first {
                crate::opencode_rules::make_opencode_ask(&mut launch, workdir)?;
            }
            // After the rules for asking, which would not know these.
            let off = self.disabled_skills(project);
            crate::skills::switch_off(&choice.provider, &off, &mut launch, &mut options);
            let github = match for_chat {
                true => self.hand_github_token(&choice.provider, &mut launch, workdir)?,
                false => None,
            };
            let result = self.spawn_agent(choice, launch, workdir, options)?;
            if let Some(chosen) = github
                && choice.provider == "claude-code"
            {
                self.note_claude_github(result.0.pid(), chosen);
            }
            if let Some(lease) = use_profile {
                lease.track_process(result.0.weak_process());
            }
            Ok(result)
        })();
        self.diagnostic_finish(
            watch,
            Operation::AgentConnect,
            if result.is_ok() {
                Outcome::Success
            } else {
                Outcome::Failed
            },
        );
        result
    }

    // ---- change review -----------------------------------------------------

    /// Files changed in the thread's work tree compared with `HEAD`. Empty
    /// when the work directory is not a git repository.
    pub fn changes(
        &self,
        thread_id: &perihelion_core::ThreadId,
    ) -> Result<Vec<perihelion_git::FileChange>> {
        let dir = self.workdir_of(thread_id)?;
        if !is_git_repo(&dir) {
            return Ok(Vec::new());
        }
        Ok(perihelion_git::status(&dir)?)
    }

    /// The unified diff of every change in the thread's work tree. Empty when
    /// the work directory is not a git repository.
    pub fn diff(&self, thread_id: &perihelion_core::ThreadId) -> Result<String> {
        let dir = self.workdir_of(thread_id)?;
        if !is_git_repo(&dir) {
            return Ok(String::new());
        }
        Ok(perihelion_git::diff_all(&dir)?)
    }

    /// Checkpoints of the thread's repository, oldest first. Empty when the
    /// work directory is not a git repository.
    pub fn checkpoints(
        &self,
        thread_id: &perihelion_core::ThreadId,
    ) -> Result<Vec<perihelion_git::Checkpoint>> {
        let dir = self.workdir_of(thread_id)?;
        if !is_git_repo(&dir) {
            return Ok(Vec::new());
        }
        Ok(perihelion_git::list_checkpoints(&dir)?)
    }

    /// Whether files changed since the thread's turn `ordinal` started. The turn is named
    /// by the caller, so a turn that starts meanwhile cannot stand in for it.
    pub fn last_turn_changed(
        &self,
        thread_id: &perihelion_core::ThreadId,
        ordinal: u32,
    ) -> Result<bool> {
        let dir = self.workdir_of(thread_id)?;
        let label = crate::rewind::run_checkpoint_label(thread_id, ordinal);
        let Some(start) = self
            .checkpoints(thread_id)?
            .into_iter()
            .rev()
            .find(|c| c.label == label)
        else {
            return Ok(false);
        };
        Ok(!perihelion_git::diff_since_checkpoint(&dir, &start.id)?.is_empty())
    }

    /// Makes the thread's work tree match the checkpoint `id`, removing files
    /// created after it.
    pub fn restore_checkpoint(
        &self,
        thread_id: &perihelion_core::ThreadId,
        id: &str,
    ) -> Result<()> {
        let dir = self.workdir_of(thread_id)?;
        Ok(perihelion_git::restore_checkpoint(&dir, id)?)
    }

    // ---- git branches, commit, push, PR ------------------------------------

    /// Branches of the thread's repository (local + deduplicated remote).
    pub fn branches(
        &self,
        thread_id: &perihelion_core::ThreadId,
    ) -> Result<Vec<perihelion_git::BranchInfo>> {
        let dir = self.workdir_of(thread_id)?;
        if !is_git_repo(&dir) {
            return Ok(Vec::new());
        }
        Ok(perihelion_git::list_branches(&dir)?)
    }

    /// Checks out `branch` in the thread's work directory and updates the
    /// thread's stored branch name.
    pub fn checkout_branch(
        &self,
        thread_id: &perihelion_core::ThreadId,
        branch: &str,
    ) -> Result<()> {
        let _use = self.use_thread_folder(thread_id)?;
        let dir = self.workdir_of(thread_id)?;
        perihelion_git::checkout_branch(&dir, branch)?;
        self.keep_branch(thread_id, branch.strip_prefix("origin/").unwrap_or(branch))
    }

    /// Notes the branch checked out from `thread_id` on the chat whose folder it is.
    fn keep_branch(&self, thread_id: &perihelion_core::ThreadId, branch: &str) -> Result<()> {
        let thread = self.thread_of(thread_id)?;
        let owner = self.folder_owner(&thread)?;
        self.inner.store.modify_thread(&owner.id, |thread| {
            thread.branch = Some(branch.to_owned());
            thread.updated_at = now_ms();
        })?;
        Ok(())
    }

    /// Creates and checks out a new branch in the thread's work directory.
    pub fn create_branch(
        &self,
        thread_id: &perihelion_core::ThreadId,
        name: &str,
        start_point: Option<&str>,
    ) -> Result<()> {
        let _use = self.use_thread_folder(thread_id)?;
        let dir = self.workdir_of(thread_id)?;
        perihelion_git::create_branch(&dir, name, start_point)?;
        self.keep_branch(thread_id, name)
    }

    /// Stages and commits all working-tree changes with `message`.
    pub fn commit_all(
        &self,
        thread_id: &perihelion_core::ThreadId,
        message: &str,
    ) -> Result<String> {
        let _use = self.use_thread_folder(thread_id)?;
        let dir = self.workdir_of(thread_id)?;
        refuse_protected_branch(&dir)?;
        Ok(perihelion_git::commit_all(&dir, message)?)
    }

    /// Pushes the current branch to its remote (never force-pushes).
    pub fn push_branch(&self, thread_id: &perihelion_core::ThreadId) -> Result<String> {
        let _use = self.use_thread_folder(thread_id)?;
        let dir = self.workdir_of(thread_id)?;
        Ok(perihelion_git::push_branch(&dir)?)
    }

    /// Commits what is left when `commit` gives a message, pushes `branch`, and
    /// opens a pull request when `pr` gives a title; returns its link. Every
    /// step first makes sure the work directory is still on `branch`: a checkout in a
    /// terminal must not send the work, or a protected branch, elsewhere.
    pub fn publish(
        &self,
        thread_id: &perihelion_core::ThreadId,
        branch: &str,
        commit: Option<&str>,
        pr: Option<&str>,
    ) -> Result<Option<String>> {
        let _use = self.use_thread_folder(thread_id)?;
        let dir = self.workdir_of(thread_id)?;
        if perihelion_git::is_protected_branch(branch) {
            return Err(Error::Invalid(format!(
                "`{branch}` is a protected branch; switch to another one first"
            )));
        }
        let repo = perihelion_git::Repo::discover(&dir)?;
        let still_here = || match repo.current_branch()? {
            Some(now) if now == branch => Ok(()),
            now => Err(Error::Invalid(format!(
                "the folder is on `{}` now, not on `{branch}`",
                now.as_deref().unwrap_or("no branch")
            ))),
        };
        still_here()?;
        if let Some(message) = commit
            && !perihelion_git::status(&dir)?.is_empty()
        {
            let message = self.commit_message_or(thread_id, &dir, message);
            // Writing it can take a minute.
            still_here()?;
            perihelion_git::commit_all(&dir, &message)?;
            still_here()?;
        }
        perihelion_git::push_branch(&dir)?;
        let Some(title) = pr else {
            return Ok(None);
        };
        let (title, body) = self.pull_request_or(thread_id, &dir, title, "");
        still_here()?;
        let url = perihelion_git::create_pr(&dir, &title, &body, false)?;
        self.auto_link(thread_id, &url, &title);
        Ok(Some(url))
    }

    /// Returns the open PR/MR for the thread's current branch, if any.
    pub fn current_pr(
        &self,
        thread_id: &perihelion_core::ThreadId,
    ) -> Result<Option<perihelion_git::PullRequestInfo>> {
        let dir = self.workdir_of(thread_id)?;
        if !is_git_repo(&dir) {
            return Ok(None);
        }
        let pr = perihelion_git::current_pr(&dir)?;
        if let Some(pr) = &pr {
            self.auto_link_branch(thread_id, &pr.url, &pr.title);
            // The link is under its plain address.
            if let Some(item) = perihelion_git::ItemRef::parse(&pr.url) {
                let url = perihelion_git::ItemRef::url(&item.repo, item.number, false);
                self.note_pull(thread_id, &url, |seen| seen.take_info(pr));
            }
        }
        Ok(pr)
    }

    /// Creates a PR/MR for the thread's current branch via `gh` or `glab`.
    pub fn create_pr(
        &self,
        thread_id: &perihelion_core::ThreadId,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<String> {
        let _use = self.use_thread_folder(thread_id)?;
        let dir = self.workdir_of(thread_id)?;
        let url = perihelion_git::create_pr(&dir, title, body, draft)?;
        self.auto_link(thread_id, &url, title);
        Ok(url)
    }

    /// Stages one file in the thread's work directory.
    pub fn stage_file(&self, thread_id: &perihelion_core::ThreadId, path: &str) -> Result<()> {
        let _use = self.use_thread_folder(thread_id)?;
        Ok(perihelion_git::stage_file(
            &self.workdir_of(thread_id)?,
            path,
        )?)
    }

    /// Removes one file from the index, keeping its work tree content.
    pub fn unstage_file(&self, thread_id: &perihelion_core::ThreadId, path: &str) -> Result<()> {
        let _use = self.use_thread_folder(thread_id)?;
        Ok(perihelion_git::unstage_file(
            &self.workdir_of(thread_id)?,
            path,
        )?)
    }

    /// Throws away the work tree changes of one file. This cannot be undone.
    pub fn discard_file(&self, thread_id: &perihelion_core::ThreadId, path: &str) -> Result<()> {
        let _use = self.use_thread_folder(thread_id)?;
        Ok(perihelion_git::discard_file(
            &self.workdir_of(thread_id)?,
            path,
        )?)
    }

    /// Commits only what is staged and returns the new commit's SHA.
    pub fn commit_staged(
        &self,
        thread_id: &perihelion_core::ThreadId,
        message: &str,
    ) -> Result<String> {
        let _use = self.use_thread_folder(thread_id)?;
        let dir = self.workdir_of(thread_id)?;
        refuse_protected_branch(&dir)?;
        Ok(perihelion_git::commit_staged(&dir, message)?)
    }

    /// Keeps only the `keep_latest` newest checkpoints of the thread's
    /// repository and returns how many were deleted.
    pub fn prune_checkpoints(
        &self,
        thread_id: &perihelion_core::ThreadId,
        keep_latest: usize,
    ) -> Result<usize> {
        let dir = self.workdir_of(thread_id)?;
        Ok(perihelion_git::prune_old_checkpoints(&dir, keep_latest)?)
    }

    /// Deletes saved `device-*.png` screenshots and returns how many went.
    pub fn prune_screenshots(&self) -> Result<usize> {
        let dir = self.inner.data_dir.join("screenshots");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(0);
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("device-")
                && name.ends_with(".png")
                && std::fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Full-text search over memories, best match first. With a `project_id`,
    /// only that project's memories and the project-less ones match.
    pub fn search_memories(
        &self,
        query: &str,
        project_id: Option<&ProjectId>,
        limit: usize,
    ) -> Result<Vec<perihelion_core::Memory>> {
        Ok(self.inner.store.search_memories(query, project_id, limit)?)
    }

    /// Fetches `origin` for the thread's repository.
    pub fn fetch_origin(&self, thread_id: &perihelion_core::ThreadId) -> Result<()> {
        Ok(perihelion_git::fetch_origin(&self.workdir_of(thread_id)?)?)
    }

    /// The directory the thread's agent works in.
    pub fn workdir_of(&self, thread_id: &perihelion_core::ThreadId) -> Result<PathBuf> {
        let thread = self.thread_of(thread_id)?;
        self.workdir(&thread)
    }

    // ---- storage -----------------------------------------------------------

    /// The directory that holds the database and the worktrees.
    /// The device hub of this data folder, shared by the panel and Settings.
    pub fn devices(&self) -> Arc<crate::Devices> {
        self.inner
            .devices
            .get_or_init(|| {
                let devices = Arc::new(crate::Devices::new(&self.inner.data_dir));
                let sources = self.device_sources().unwrap_or_default();
                // Nothing is there to end yet, and nothing connects before a listing.
                devices.set_sources(&sources, None, &self.device_wiring())();
                devices
            })
            .clone()
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    /// Disk use of the database and the engine-owned worktrees.
    pub fn storage_stats(&self) -> Result<StorageStats> {
        let dir = &self.inner.data_dir;
        let database = database_path(dir);
        let db_bytes = ["db", "db-wal", "db-shm"]
            .iter()
            .filter_map(|end| std::fs::metadata(database.with_extension(end)).ok())
            .map(|m| m.len())
            .sum();
        let dirs = self.made_worktrees();
        let logs_bytes = ["perihelion.log", "perihelion.log.1", "crash.log"]
            .iter()
            .filter_map(|name| std::fs::metadata(dir.join(name)).ok())
            .map(|m| m.len())
            .sum();
        Ok(StorageStats {
            db_bytes,
            screenshots_bytes: dir_size(&dir.join("screenshots")),
            logs_bytes,
            worktrees_bytes: dirs.iter().map(|d| dir_size(d)).sum(),
            worktree_count: dirs.len(),
            data_dir: dir.clone(),
        })
    }

    // ---- workflows ---------------------------------------------------------

    /// Starts a thread for the saved workflow `workflow_id` and returns it
    /// with the workflow prompt to send. Isolation follows the project's default.
    pub fn start_workflow_thread(
        &self,
        workflow_id: &str,
        project_id: &ProjectId,
    ) -> Result<(Thread, String)> {
        let settings = self.settings()?;
        let wf = settings
            .workflows
            .into_iter()
            .find(|w| w.id == workflow_id)
            .ok_or_else(|| Error::not_found("workflow", workflow_id))?;
        let isolation = self.default_isolation(project_id);
        let thread =
            self.create_thread(project_id, &format!("Workflow: {}", wf.name), isolation)?;
        if let Err(error) = self.record_workflow_run(&wf.name, &thread.id) {
            log::warn!("listing a workflow run: {error}");
        }
        Ok((thread, wf.prompt))
    }

    // ---- search ------------------------------------------------------------

    /// Full-text search over the items of every thread, best match first.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        Ok(self.inner.store.search_items(query, limit)?)
    }

    /// The best message of each chat `wanted` takes that says `query`, best chat first.
    pub fn search_messages(
        &self,
        query: &str,
        limit: usize,
        wanted: impl Fn(&ThreadId) -> bool,
    ) -> Result<Vec<SearchHit>> {
        Ok(self.inner.store.search_messages(query, limit, wanted)?)
    }
}

pub(crate) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// Worktree directories under `root`, laid out as `<project>/<leaf>`.
pub(crate) fn worktree_dirs(root: &Path) -> Vec<PathBuf> {
    subdirs(root)
        .iter()
        .flat_map(|p| subdirs(p))
        .flat_map(laid_out_checkouts)
        .collect()
}

/// The checkouts a `worktreeLayout` made inside the chat folder `dir`, or
/// `dir` itself.
fn laid_out_checkouts(dir: PathBuf) -> Vec<PathBuf> {
    if dir.join(".git").symlink_metadata().is_ok() {
        return vec![dir];
    }
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let inside: Vec<PathBuf> = subdirs(&dir)
        .into_iter()
        .filter(|sub| {
            let sub_name = sub.file_name().unwrap_or_default().to_string_lossy();
            sub_name.split('+').next() == Some(&*name) && sub.join(".git").is_file()
        })
        .collect();
    if inside.is_empty() { vec![dir] } else { inside }
}

/// Total file size below `dir`; symlinks are counted, never followed.
pub(crate) fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(_) => e.metadata().map_or(0, |m| m.len()),
            Err(_) => 0,
        })
        .sum()
}

/// Whether `dir` is inside a git work tree.
pub(crate) fn is_git_repo(dir: &Path) -> bool {
    perihelion_git::Repo::discover(dir).is_ok()
}

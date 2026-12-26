//! What each permission mode answers on its own, and which of an agent's
//! session modes it selects. Permission rules are checked before any of this.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use perihelion_acp::{
    McpServerSpec, ModeOption, PermissionKind, PermissionOption, SessionConfig, ToolKind,
    is_protected_path, path_in_folders,
};
use perihelion_core::{ProjectId, ThreadId};

use crate::engine::Engine;
use crate::error::Result;
use crate::linked::same_server;
use crate::settings::{InteractionMode, RuntimeMode};

/// What one tool call and its permission requests said it changes.
#[derive(Clone, Debug, Default)]
pub struct ToolChange {
    edit: bool,
    other_kind: bool,
    unreadable: bool,
    reads: bool,
    writes: bool,
    paths: BTreeSet<String>,
    named: BTreeSet<String>,
}

impl ToolChange {
    /// Adds what one message said. Nothing said earlier is ever taken back.
    pub fn add(&mut self, kind: Option<ToolKind>, paths: Option<&[String]>, named: &[String]) {
        match kind {
            Some(ToolKind::Edit) => self.edit = true,
            Some(ToolKind::Other) | None => {}
            Some(ToolKind::Read | ToolKind::Search) => {
                self.other_kind = true;
                self.reads = true;
            }
            Some(_) => {
                self.other_kind = true;
                self.writes = true;
            }
        }
        self.named.extend(named.iter().cloned());
        match paths {
            Some(paths) => self.paths.extend(paths.iter().cloned()),
            None => self.unreadable = true,
        }
    }

    /// Names a file that can run code later or loosen permissions, and is
    /// not known to only read. No mode and no allow rule answers it.
    pub fn touches_protected(&self, cwd: &Path) -> bool {
        let only_reads = self.reads && !self.edit && !self.writes;
        !only_reads
            && self
                .named
                .iter()
                .chain(&self.paths)
                .any(|path| is_protected_path(cwd, path))
    }

    /// A file edit, naming at least one path, all of them inside `cwd` or
    /// `extra` once resolved.
    pub fn is_edit_inside(&self, cwd: &Path, extra: &[PathBuf]) -> bool {
        self.edit
            && !self.other_kind
            && !self.unreadable
            // A text that only may be a file name does not make an edit known.
            && !self.named.is_empty()
            && !self.paths.is_empty()
            && self
                .paths
                .iter()
                .all(|path| path_in_folders(cwd, extra, path))
    }
}

/// The option the mode picks without asking, or `None` when the user decides.
///
/// Only ever `AllowOnce`, so a mode never grants anything lasting inside the
/// agent. `reviews_own` is [`Engine::reviews_own_permissions`].
pub fn mode_permission(
    mode: RuntimeMode,
    reviews_own: bool,
    edit_inside: bool,
    options: &[PermissionOption],
) -> Option<String> {
    let approve = match mode {
        RuntimeMode::ApprovalRequired => false,
        RuntimeMode::AutoAcceptEdits => edit_inside,
        // The agent reviews its own actions and sends on what it won't decide.
        RuntimeMode::Auto => !reviews_own,
        RuntimeMode::FullAccess => true,
    };
    options
        .iter()
        .filter(|_| approve)
        .find(|option| option.kind == PermissionKind::AllowOnce)
        .map(|option| option.id.clone())
}

impl Engine {
    /// False only for ACP Registry and custom agents, which have no automatic
    /// review of their own. Anything unknown counts as reviewing, so it asks.
    pub fn reviews_own_permissions(&self, provider: &str) -> bool {
        let preset = perihelion_acp::presets().iter().any(|p| p.id == provider);
        preset
            || !self
                .custom_providers()
                .is_ok_and(|list| list.iter().any(|c| c.id == provider))
    }
}

/// Whether Perihelion's folder check may answer an edit under Auto-accept edits.
/// Claude Code and Codex approve ordinary edits themselves in their edit mode,
/// so what they still send then is what they held back, and the user decides.
pub fn folder_check_applies(provider: &str, config: Option<&SessionConfig>) -> bool {
    // Muse is not offered Auto-accept edits: a chat in that mode is asked.
    if provider == "muse" {
        return false;
    }
    if !matches!(provider, "claude-code" | "codex") {
        return true;
    }
    let Some(config) = config.filter(|config| !config.available_modes.is_empty()) else {
        return true;
    };
    let edits = known_mode_ids(provider, RuntimeMode::AutoAcceptEdits).unwrap_or_default();
    // A mode that isn't known may be the edit mode.
    config.current_mode_id.as_deref().is_some_and(|current| {
        !edits.contains(&current) && !words(current).contains(&"plan".into())
    })
}

/// How the mode a session is in compares to the chat's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeStanding {
    /// At most as loose as the chat's mode, or the agent has no modes.
    Within,
    /// Looser, or not known to be within: nothing may be sent.
    Looser,
    /// An agent whose mode names say nothing: its own mode decides.
    Unknown,
}

/// The mode level a mode id of `provider` stands for, if Perihelion can tell.
fn level_of(provider: &str, mode: &ModeOption) -> Option<RuntimeMode> {
    let says_plan = |text: &str| words(text).iter().any(|word| word == "plan");
    if says_plan(&mode.id) || says_plan(&mode.name) {
        return Some(RuntimeMode::ApprovalRequired);
    }
    if known_mode_ids(provider, RuntimeMode::ApprovalRequired).is_some() {
        return RuntimeMode::ALL.iter().copied().find(|level| {
            known_mode_ids(provider, *level).is_some_and(|ids| ids.contains(&mode.id.as_str()))
        });
    }
    // The loosest reading that fits wins.
    RuntimeMode::ALL.iter().rev().copied().find(|level| {
        (says(*level, &mode.id) || says(*level, &mode.name))
            && (*level != RuntimeMode::ApprovalRequired || !refuses_asking(mode))
    })
}

/// Where a session in `current` stands for a chat in `runtime`.
pub fn mode_standing(
    provider: &str,
    runtime: RuntimeMode,
    interaction: InteractionMode,
    config: &SessionConfig,
    current: Option<&str>,
) -> ModeStanding {
    // OpenCode's modes are agents, not permission levels: what it asks about
    // is set as it starts, see `opencode_rules`.
    if config.available_modes.is_empty()
        || provider == "opencode"
        || runtime == RuntimeMode::FullAccess
        || current.is_some()
            && current == acp_mode_for(provider, runtime, interaction, config).as_deref()
    {
        return ModeStanding::Within;
    }
    let level = current.and_then(|id| {
        let mode = config.available_modes.iter().find(|m| m.id == id);
        level_of(
            provider,
            &mode.cloned().unwrap_or_else(|| ModeOption {
                id: id.to_owned(),
                name: id.to_owned(),
                description: None,
            }),
        )
    });
    match level {
        Some(level) if level <= runtime => ModeStanding::Within,
        None if known_mode_ids(provider, runtime).is_none() => ModeStanding::Unknown,
        _ => ModeStanding::Looser,
    }
}

/// Tells Perihelion's MCP server which chat's agent started it.
pub(crate) const CALLER_CHAT_ENV: &str = "PERIHELION_CALLER_CHAT";

pub(crate) fn chat_mode_key(id: &ThreadId) -> String {
    format!("chat_mode:{id}")
}

/// Holds how the chat's latest turn ran: `plan`, `default` when the user
/// started it outside plan mode, or `agent` when only an agent or Perihelion did.
fn chat_plan_key(id: &ThreadId) -> String {
    format!("chat_interaction:{id}")
}

impl Engine {
    /// The mode new chats of `project` start in: the project's own, else the
    /// one from Settings. Supervised when either can't be read.
    pub fn default_runtime_mode(&self, project: &ProjectId) -> RuntimeMode {
        match (self.project_defaults(project), self.settings()) {
            (Ok(own), Ok(settings)) => {
                self.cap_runtime_mode(own.runtime_mode.unwrap_or(settings.runtime_mode))
            }
            _ => RuntimeMode::ApprovalRequired,
        }
    }

    /// The mode `chat` runs in. Every chat stores one when it is made, so a
    /// missing one (a restored backup) is Supervised.
    pub fn chat_runtime_mode(&self, chat: &ThreadId) -> RuntimeMode {
        match self.store().get_setting(&chat_mode_key(chat)) {
            Ok(Some(id)) => self.cap_runtime_mode(RuntimeMode::from_id(&id)),
            _ => RuntimeMode::ApprovalRequired,
        }
    }

    /// Once, when the engine first starts with a mode per chat: every chat
    /// keeps the mode in force now, whatever the default becomes later.
    pub(crate) fn write_chat_modes(&self) -> Result<()> {
        const DONE: &str = "chat_modes_written";
        if self.store().get_setting(DONE)?.is_some() {
            return Ok(());
        }
        for project in self.projects()? {
            let mode = self.default_runtime_mode(&project.id);
            for chat in self.store().list_threads(&project.id)? {
                if self
                    .store()
                    .get_setting(&chat_mode_key(&chat.id))?
                    .is_none()
                {
                    self.set_chat_runtime_mode(&chat.id, mode)?;
                }
            }
        }
        Ok(self.store().set_setting(DONE, "1")?)
    }

    /// The mode of the chat whose agent asks for something. A caller that
    /// isn't named or isn't known counts as Supervised.
    pub(crate) fn caller_runtime_mode(&self, caller: Option<&ThreadId>) -> RuntimeMode {
        caller.map_or(RuntimeMode::ApprovalRequired, |chat| {
            self.chat_runtime_mode(chat)
        })
    }

    /// Why `caller` may not ask for anything: its chat was deleted.
    pub(crate) fn gone_caller_refusal(&self, caller: Option<&ThreadId>) -> Option<String> {
        let gone = !matches!(self.store().get_thread(caller?), Ok(Some(_)));
        gone.then(|| {
            "The chat that sent this no longer exists, so Perihelion did not send the message."
                .into()
        })
    }

    /// Notes the mode a turn of `chat` runs in, and whether the user started
    /// it. Plan mode is one switch for the app, so this is what tells a chat
    /// that still plans, and one the user runs outside plan mode.
    pub fn record_chat_interaction(
        &self,
        chat: &ThreadId,
        mode: InteractionMode,
        by_user: bool,
    ) -> Result<()> {
        let key = chat_plan_key(chat);
        let value = match mode {
            InteractionMode::Plan => "plan",
            _ if by_user => "default",
            _ if self.store().get_setting(&key)?.as_deref() == Some("default") => "default",
            _ => "agent",
        };
        Ok(self.store().set_setting(&key, value)?)
    }

    /// Whether the latest turn of `chat` ran in plan mode.
    pub(crate) fn chat_planning(&self, chat: &ThreadId) -> std::result::Result<bool, String> {
        let ran = self.store().get_setting(&chat_plan_key(chat));
        Ok(ran.map_err(|e| e.to_string())?.as_deref() == Some("plan"))
    }

    /// Why a planning `caller` may not have `target` (`None`: a new chat) run
    /// a message now: it would work outside plan mode, and the user never
    /// started it that way. As T3's `threadAccess.ts`.
    pub(crate) fn plan_refusal(
        &self,
        caller: Option<&ThreadId>,
        target: Option<&ThreadId>,
    ) -> Option<String> {
        let ran = |chat: &ThreadId| self.store().get_setting(&chat_plan_key(chat));
        let planning = !matches!(ran(caller?), Ok(mode) if mode.as_deref() != Some("plan"));
        let plans_too = self
            .settings()
            .is_ok_and(|settings| settings.interaction_mode == InteractionMode::Plan);
        let users_choice =
            target.is_some_and(|target| matches!(ran(target), Ok(Some(mode)) if mode == "default"));
        (planning && !plans_too && !users_choice).then(|| {
            "The chat that sent this is planning, so Perihelion did not have another chat work outside \
             plan mode. The user can send the message in that chat."
                .into()
        })
    }

    /// Why the agent of `caller` may not change anything on the host: it plans. Unlike
    /// [`Self::plan_refusal`], the app planning too does not make that all right.
    pub(crate) fn forge_write_refusal(&self, caller: Option<&ThreadId>) -> Option<String> {
        let recorded = caller.map_or(Ok(None), |chat| {
            self.store().get_setting(&chat_plan_key(chat))
        });
        let planning = match recorded {
            Ok(Some(mode)) => mode == "plan",
            Ok(None) => self
                .settings()
                .map_or(true, |s| s.interaction_mode == InteractionMode::Plan),
            Err(_) => true,
        };
        planning.then(|| {
            "This chat is planning, so Perihelion did not change anything on the host. Leave plan \
             mode and ask again."
                .into()
        })
    }

    /// Why the agent of `caller` may not have `target` run a message: the
    /// caller is gone, or the target would be allowed more than the caller is.
    pub(crate) fn caller_refusal(
        &self,
        caller: Option<&ThreadId>,
        target: &ThreadId,
    ) -> Option<String> {
        self.gone_caller_refusal(caller)
            .or_else(|| self.plan_refusal(caller, Some(target)))
            .or_else(|| self.mode_refusal(caller, target))
    }

    /// Why `target` would be allowed more than `caller` is.
    pub(crate) fn mode_refusal(
        &self,
        caller: Option<&ThreadId>,
        target: &ThreadId,
    ) -> Option<String> {
        let (limit, mode) = (
            self.caller_runtime_mode(caller),
            self.chat_runtime_mode(target),
        );
        (mode > limit).then(|| {
            format!(
                "That chat runs in {}, above the {} limit of the chat that sent this, so Perihelion \
                 did not send the message. The user can send it in that chat.",
                mode.label(),
                limit.label()
            )
        })
    }

    pub fn set_chat_runtime_mode(&self, chat: &ThreadId, mode: RuntimeMode) -> Result<()> {
        if self.cap_runtime_mode(mode) != mode {
            return Err(self.refused_by_policy(&format!("{} mode", mode.label())));
        }
        Ok(self.store().set_setting(&chat_mode_key(chat), mode.id())?)
    }

    /// Gives `chat` the mode of the chat it was started from.
    pub(crate) fn inherit_runtime_mode(&self, chat: &ThreadId, from: &ThreadId) -> Result<()> {
        self.set_chat_runtime_mode(chat, self.chat_runtime_mode(from))
    }

    /// Names `chat` to Perihelion's own MCP server among `servers`, so chats its
    /// agent starts are no looser than it is.
    /// The first time, it also keeps the repository the chat's forge tools act on, or that it
    /// had none when it got them: such a chat takes none later, so "Always allow" never comes
    /// to cover one.
    pub fn name_caller_chat(&self, servers: &mut [McpServerSpec], chat: &ThreadId) {
        let own = self.builtin_mcp();
        let is_own = |server: &McpServerSpec| own.as_ref().is_some_and(|o| same_server(server, o));
        if matches!(self.tool_repo(chat), Ok(None)) {
            let slug = match self.origin_of(chat) {
                Ok(repo) => Some(repo.slug()),
                Err(_) => servers.iter().any(is_own).then(String::new),
            };
            if let Some(slug) = slug
                && let Err(error) = self.pin_tool_repo(chat, &slug)
            {
                log::warn!("could not keep the repository of {chat}: {error}");
            }
        }
        for server in servers.iter_mut().filter(|s| is_own(s)) {
            server.env.retain(|(name, _)| name != CALLER_CHAT_ENV);
            server
                .env
                .push((CALLER_CHAT_ENV.to_owned(), chat.to_string()));
        }
    }
}

/// The mode ids `provider`'s adapter reports for `mode`, or `None` for an
/// agent whose ids Perihelion does not know.
fn known_mode_ids(provider: &str, mode: RuntimeMode) -> Option<&'static [&'static str]> {
    let ids: [&[&str]; 4] = match provider {
        "claude-code" => [
            &["default"],
            &["acceptEdits"],
            &["auto"],
            &["bypassPermissions"],
        ],
        // Older codex-acp releases call workspace access `auto` ("Default").
        "codex" => [
            &["read-only"],
            &["workspace-write", "auto"],
            &["agent"],
            &["agent-full-access", "full-access"],
        ],
        "antigravity" => [&["default"], &["auto_edit"], &["auto"], &["yolo"]],
        "gemini" => [&["default"], &["autoEdit"], &[], &["yolo"]],
        // Muse has no mode that accepts edits, as in T3 Code.
        "muse" => [&["supervised"], &[], &["auto"], &["full-access"]],
        // Its modes are agents, not permission levels.
        "opencode" => [&[], &[], &[], &[]],
        _ => return None,
    };
    Some(match mode {
        RuntimeMode::ApprovalRequired => ids[0],
        RuntimeMode::AutoAcceptEdits => ids[1],
        RuntimeMode::Auto => ids[2],
        RuntimeMode::FullAccess => ids[3],
    })
}

/// `acceptEdits`, `accept_edits` and "Accept edits" all read `accept edits`.
fn words(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut lower_before = false;
    for c in text.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && lower_before) {
            words.push(String::new());
        }
        lower_before = c.is_lowercase();
        if c.is_alphanumeric() {
            words
                .last_mut()
                .expect("never empty")
                .extend(c.to_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

fn says(mode: RuntimeMode, text: &str) -> bool {
    let words = words(text);
    let has = |word: &str| words.iter().any(|w| w == word);
    match mode {
        RuntimeMode::ApprovalRequired => {
            ["default", "ask", "approval", "supervised", "readonly"]
                .iter()
                .any(|word| has(word))
                || (has("read") && has("only"))
        }
        RuntimeMode::AutoAcceptEdits => {
            (has("accept") || has("auto")) && (has("edit") || has("edits"))
        }
        RuntimeMode::Auto => matches!(
            words.join(" ").as_str(),
            "auto" | "auto mode" | "auto review"
        ),
        RuntimeMode::FullAccess => ["bypass", "full", "yolo"].iter().any(|word| has(word)),
    }
}

/// A name that reads as asking but means the opposite: "Never ask".
fn refuses_asking(mode: &ModeOption) -> bool {
    const WORDS: [&str; 12] = [
        "never", "no", "not", "don", "dont", "without", "skip", "off", "bypass", "full", "yolo",
        "auto",
    ];
    words(&mode.id)
        .iter()
        .chain(&words(&mode.name))
        .any(|word| WORDS.contains(&word.as_str()))
}

fn mode_of<'a>(
    provider: &str,
    mode: RuntimeMode,
    modes: &'a [ModeOption],
) -> Option<&'a ModeOption> {
    let known = known_mode_ids(provider, mode);
    let exact = known
        .into_iter()
        .flatten()
        .find_map(|id| modes.iter().find(|m| m.id == *id));
    // By word for unknown agents. A known one is only ever read by word for
    // asking, which can't grant it anything.
    exact.or_else(|| {
        let asking = mode == RuntimeMode::ApprovalRequired;
        if known.is_some() && !asking {
            return None;
        }
        let fits = |m: &&ModeOption| !asking || !refuses_asking(m);
        // An id everybody uses for asking beats a word in a name.
        const ASKING_IDS: [&str; 5] = [
            "ask",
            "approval-required",
            "supervised",
            "read-only",
            "default",
        ];
        ASKING_IDS
            .iter()
            .filter(|_| asking)
            .find_map(|id| modes.iter().filter(fits).find(|m| m.id == *id))
            .or_else(|| {
                modes
                    .iter()
                    .filter(fits)
                    .find(|m| says(mode, &m.id) || says(mode, &m.name))
            })
    })
}

/// The agent's session mode for the two selectors, if it has one. Auto-accept
/// edits and Auto fall back to the agent's asking mode.
pub fn acp_mode_for(
    provider: &str,
    runtime: RuntimeMode,
    interaction: InteractionMode,
    config: &SessionConfig,
) -> Option<String> {
    let modes = &config.available_modes;
    if interaction == InteractionMode::Plan
        && let Some(plan) = modes.iter().find(|m| {
            m.id.to_lowercase().contains("plan") || m.name.to_lowercase().contains("plan")
        })
    {
        return Some(plan.id.clone());
    }
    mode_of(provider, runtime, modes)
        .or_else(|| match runtime {
            RuntimeMode::AutoAcceptEdits | RuntimeMode::Auto => {
                mode_of(provider, RuntimeMode::ApprovalRequired, modes)
            }
            _ => None,
        })
        .map(|m| m.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeMode::{
        ApprovalRequired as Ask, Auto, AutoAcceptEdits as Edits, FullAccess as Full,
    };

    fn options() -> Vec<PermissionOption> {
        [
            ("no", PermissionKind::RejectOnce),
            ("always", PermissionKind::AllowAlways),
            ("yes", PermissionKind::AllowOnce),
        ]
        .map(|(id, kind)| PermissionOption {
            id: id.into(),
            label: id.into(),
            kind,
        })
        .into()
    }

    fn change(kind: Option<ToolKind>, paths: Option<&[&str]>) -> ToolChange {
        let paths: Option<Vec<String>> =
            paths.map(|paths| paths.iter().map(|p| (*p).to_owned()).collect());
        let mut change = ToolChange::default();
        // What a call says it changes is also what it names.
        change.add(kind, paths.as_deref(), paths.as_deref().unwrap_or_default());
        change
    }

    #[test]
    fn provider_mode_and_request_decide_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine
            .upsert_custom_provider(crate::settings::CustomProviderConfig {
                id: "registry-some".into(),
                label: "Some".into(),
                program: "some".into(),
                args: Vec::new(),
                env: Vec::new(),
                enabled: true,
                default_model: "default".into(),
                registry: None,
            })
            .unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join("src")).unwrap();
        let inside = change(Some(ToolKind::Edit), Some(&["src/a.rs"]));
        let command = change(Some(ToolKind::Execute), Some(&[]));
        for (provider, mode, request, approved) in [
            ("claude-code", Ask, &inside, false),
            ("claude-code", Edits, &inside, true),
            ("claude-code", Edits, &command, false),
            ("claude-code", Auto, &inside, false),
            ("claude-code", Auto, &command, false),
            ("codex", Auto, &command, false),
            ("antigravity", Auto, &command, false),
            ("opencode", Auto, &command, false),
            ("perihelion-demo", Auto, &command, false),
            ("never-heard-of-it", Auto, &command, false),
            ("registry-some", Ask, &command, false),
            ("registry-some", Edits, &command, false),
            ("registry-some", Auto, &command, true),
            ("claude-code", Full, &command, true),
        ] {
            let got = mode_permission(
                mode,
                engine.reviews_own_permissions(provider),
                request.is_edit_inside(&work, &[]),
                &options(),
            );
            assert_eq!(got.is_some(), approved, "{provider} {mode:?} {request:?}");
            assert!(got.is_none_or(|id| id == "yes"));
        }
        // Never a reject option or `AllowAlways` when `AllowOnce` is missing.
        assert_eq!(mode_permission(Full, true, true, &options()[..2]), None);
    }

    #[test]
    fn only_edits_inside_the_chats_folders_are_verified() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let other = dir.path().join("other");
        let outside = dir.path().join("outside");
        for dir in [&work, &other, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, work.join("link")).unwrap();
            std::os::unix::fs::symlink(dir.path().join("gone"), work.join("dangling")).unwrap();
        }
        let extra = [other.clone()];
        let inside = |paths: &[&str]| {
            change(Some(ToolKind::Edit), Some(paths)).is_edit_inside(&work, &extra)
        };
        let in_work = work.join("new/file.rs").display().to_string();
        let in_other = other.join("file.rs").display().to_string();
        let out = outside.join("file.rs").display().to_string();
        assert!(inside(&["a.rs"]));
        assert!(inside(&[&in_work, &in_other]));
        assert!(!inside(&[&out]));
        assert!(!inside(&["a.rs", &out]));
        assert!(!inside(&["../outside/file.rs"]));
        assert!(!inside(&["missing/../../outside/file.rs"]));
        #[cfg(unix)]
        {
            assert!(!inside(&["link/file.rs"]));
            assert!(!inside(&["link/../escaped.rs"]));
            // Inside to the OS, outside to an agent that drops `..` first.
            std::fs::create_dir_all(work.join("d1/d2")).unwrap();
            std::os::unix::fs::symlink(work.join("d1/d2"), work.join("deep")).unwrap();
            assert!(inside(&["deep/a.rs"]));
            assert!(!inside(&["deep/../../a.rs"]));
            assert!(!inside(&["dangling"]));
        }
        assert!(!inside(&[]));
        assert!(!change(Some(ToolKind::Edit), None).is_edit_inside(&work, &[]));
        assert!(!change(None, Some(&["a.rs"])).is_edit_inside(&work, &[]));
        assert!(!change(Some(ToolKind::Delete), Some(&["a.rs"])).is_edit_inside(&work, &[]));
        // A later message can only take away.
        let mut both = change(Some(ToolKind::Edit), Some(&["a.rs"]));
        both.add(Some(ToolKind::Execute), Some(&[]), &[]);
        assert!(!both.is_edit_inside(&work, &[]));
        let mut unread = change(Some(ToolKind::Edit), Some(&["a.rs"]));
        unread.add(None, None, &[]);
        assert!(!unread.is_edit_inside(&work, &[]));
        // Texts that only may be file names are no paths of the call's own.
        let mut loose = ToolChange::default();
        loose.add(Some(ToolKind::Edit), Some(&["a.rs".to_owned()]), &[]);
        assert!(!loose.is_edit_inside(&work, &[]));
    }

    #[test]
    fn each_chat_keeps_its_own_mode() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir_all(&folder).unwrap();
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let project = engine.add_project(&folder).unwrap();
        let new_chat = |title: &str| {
            engine
                .create_thread(&project.id, title, crate::Isolation::ProjectRoot)
                .unwrap()
                .id
        };
        let first = new_chat("first");
        engine.update_settings(|s| s.runtime_mode = Full).unwrap();
        assert_eq!(engine.chat_runtime_mode(&first), Ask);
        assert_eq!(engine.chat_runtime_mode(&new_chat("second")), Full);
        engine
            .save_project_defaults(
                &project.id,
                &crate::ProjectDefaults {
                    runtime_mode: Some(Edits),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(engine.chat_runtime_mode(&new_chat("third")), Edits);
        engine.set_chat_runtime_mode(&first, Auto).unwrap();
        assert_eq!(engine.chat_runtime_mode(&first), Auto);
        assert_eq!(engine.settings().unwrap().runtime_mode, Full);
        // A fork runs as the chat it came from, not as the default.
        let fork = engine.fork_thread(&first, None, "fork").unwrap();
        assert_eq!(engine.chat_runtime_mode(&fork.id), Auto);
        // Only Perihelion's own server is told who is asking.
        let own = McpServerSpec {
            name: "perihelion".into(),
            command: "perihelion".into(),
            ..McpServerSpec::default()
        };
        let other = McpServerSpec {
            command: "other".into(),
            ..own.clone()
        };
        engine.set_builtin_mcp(Some(own.clone()));
        let mut servers = [own, other];
        engine.name_caller_chat(&mut servers, &first);
        assert_eq!(
            servers[0].env,
            [(CALLER_CHAT_ENV.to_owned(), first.to_string())]
        );
        assert!(servers[1].env.is_empty());
    }

    #[test]
    fn reported_modes_and_the_selected_mode_give_the_id() {
        let config = |modes: &[(&str, &str)]| SessionConfig {
            available_modes: modes
                .iter()
                .map(|(id, name)| ModeOption {
                    id: (*id).into(),
                    name: (*name).into(),
                    description: None,
                })
                .collect(),
            ..SessionConfig::default()
        };
        let claude = config(&[
            ("default", "Manual"),
            ("acceptEdits", "Accept edits"),
            ("plan", "Plan"),
            ("auto", "Auto"),
            ("bypassPermissions", "Bypass permissions"),
        ]);
        let codex = config(&[
            ("read-only", "Read-only"),
            ("workspace-write", "Workspace access"),
            ("agent", "Auto review"),
            ("agent-full-access", "Full access"),
        ]);
        let old_codex = config(&[
            ("read-only", "Read Only"),
            ("auto", "Default"),
            ("full-access", "Full Access"),
        ]);
        let locked_codex = config(&[("auto", "Default"), ("full-access", "Full Access")]);
        let agy = config(&[
            ("default", "Default"),
            ("auto_edit", "Auto edit"),
            ("yolo", "YOLO"),
        ]);
        let opencode = config(&[
            ("build", "build"),
            ("fullstack", "fullstack"),
            ("auto", "auto"),
        ]);
        let other = config(&[
            ("autoEdit", "Auto edit"),
            ("ask", "Ask"),
            ("fullstack", "Fullstack"),
        ]);
        let negated = config(&[("never-ask", "Never ask"), ("yolo", "Ask nothing")]);
        let both = config(&[("careful", "Ask first"), ("ask", "Manual")]);
        for (provider, modes, mode, id) in [
            ("registry-x", &negated, Ask, None),
            ("registry-x", &both, Ask, Some("ask")),
            ("claude-code", &claude, Ask, Some("default")),
            ("claude-code", &claude, Edits, Some("acceptEdits")),
            ("claude-code", &claude, Auto, Some("auto")),
            ("claude-code", &claude, Full, Some("bypassPermissions")),
            ("codex", &codex, Ask, Some("read-only")),
            ("codex", &codex, Edits, Some("workspace-write")),
            ("codex", &codex, Auto, Some("agent")),
            ("codex", &codex, Full, Some("agent-full-access")),
            ("codex", &old_codex, Ask, Some("read-only")),
            ("codex", &old_codex, Edits, Some("auto")),
            ("codex", &old_codex, Auto, Some("read-only")),
            ("codex", &old_codex, Full, Some("full-access")),
            ("codex", &locked_codex, Ask, None),
            ("antigravity", &agy, Edits, Some("auto_edit")),
            ("antigravity", &agy, Auto, Some("default")),
            ("antigravity", &agy, Full, Some("yolo")),
            ("opencode", &opencode, Ask, None),
            ("opencode", &opencode, Auto, None),
            ("opencode", &opencode, Full, None),
            ("cursor", &other, Ask, Some("ask")),
            ("cursor", &other, Edits, Some("autoEdit")),
            ("cursor", &other, Auto, Some("ask")),
            ("cursor", &other, Full, None),
        ] {
            assert_eq!(
                acp_mode_for(provider, mode, InteractionMode::Default, modes).as_deref(),
                id,
                "{provider} {mode:?}"
            );
        }
        assert_eq!(
            acp_mode_for("claude-code", Full, InteractionMode::Plan, &claude).as_deref(),
            Some("plan")
        );
    }

    fn session(current: &str, modes: &[&str]) -> SessionConfig {
        SessionConfig {
            current_mode_id: Some(current.into()),
            available_modes: modes
                .iter()
                .map(|id| ModeOption {
                    id: (*id).into(),
                    name: (*id).into(),
                    description: None,
                })
                .collect(),
            ..SessionConfig::default()
        }
    }

    #[test]
    fn the_folder_check_leaves_an_edit_modes_leftovers_to_the_user() {
        let claude = |current: &str| session(current, &["default", "acceptEdits", "plan"]);
        assert!(!folder_check_applies(
            "claude-code",
            Some(&claude("acceptEdits"))
        ));
        assert!(!folder_check_applies("claude-code", Some(&claude("plan"))));
        assert!(folder_check_applies(
            "claude-code",
            Some(&claude("default"))
        ));
        assert!(!folder_check_applies(
            "codex",
            Some(&session("auto", &["auto"]))
        ));
        assert!(folder_check_applies(
            "codex",
            Some(&session("read-only", &["read-only"]))
        ));
        let mut unknown = claude("default");
        unknown.current_mode_id = None;
        assert!(!folder_check_applies("claude-code", Some(&unknown)));
        assert!(folder_check_applies("claude-code", None));
        assert!(folder_check_applies(
            "cursor",
            Some(&session("edit", &["edit"]))
        ));
    }

    #[test]
    fn a_session_looser_than_the_chat_is_told_apart() {
        use ModeStanding::{Looser, Unknown, Within};
        let codex = ["agent", "agent-full-access"];
        for (provider, chat, current, modes, standing) in [
            ("codex", Ask, "agent-full-access", &codex[..], Looser),
            ("codex", Ask, "agent", &codex[..], Looser),
            ("codex", Auto, "agent", &codex[..], Within),
            ("codex", Full, "agent-full-access", &codex[..], Within),
            ("claude-code", Ask, "dontAsk", &["dontAsk"][..], Looser),
            ("claude-code", Edits, "default", &["default"][..], Within),
            ("opencode", Ask, "build", &["build"][..], Within),
            ("cursor", Ask, "agent", &["agent"][..], Unknown),
            ("cursor", Ask, "yolo", &["yolo"][..], Looser),
            ("cursor", Ask, "never-ask", &["never-ask"][..], Unknown),
            ("cursor", Ask, "plan", &["plan"][..], Within),
        ] {
            assert_eq!(
                mode_standing(
                    provider,
                    chat,
                    InteractionMode::Default,
                    &session(current, modes),
                    Some(current)
                ),
                standing,
                "{provider} {chat:?} {current}"
            );
        }
        let none = SessionConfig::default();
        assert_eq!(
            mode_standing("codex", Ask, InteractionMode::Default, &none, None),
            Within
        );
    }

    #[test]
    fn protected_files_are_asked_about_unless_only_read() {
        let dir = tempfile::tempdir().unwrap();
        let named = |kind, path: &str| {
            let mut change = ToolChange::default();
            change.add(kind, Some(&[]), &[path.to_owned()]);
            change.touches_protected(dir.path())
        };
        for kind in [Some(ToolKind::Edit), Some(ToolKind::Delete), None] {
            assert!(named(kind, ".claude/settings.json"), "{kind:?}");
            assert!(!named(kind, "src/a.rs"), "{kind:?}");
        }
        assert!(!named(Some(ToolKind::Read), ".git/config"));
    }

    #[test]
    fn chats_from_before_keep_the_mode_in_force_at_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&folder).unwrap();
        let old = {
            let engine = Engine::open(&data).unwrap();
            let project = engine.add_project(&folder).unwrap();
            let old = engine
                .create_thread(&project.id, "old", crate::Isolation::ProjectRoot)
                .unwrap()
                .id;
            // As an earlier version left it: no mode of its own, not marked.
            engine.store().delete_setting(&chat_mode_key(&old)).unwrap();
            engine.store().delete_setting("chat_modes_written").unwrap();
            engine.update_settings(|s| s.runtime_mode = Edits).unwrap();
            old
        };
        let engine = Engine::open(&data).unwrap();
        engine.update_settings(|s| s.runtime_mode = Full).unwrap();
        assert_eq!(engine.chat_runtime_mode(&old), Edits);
        // A chat that still has none, such as a restored one, asks.
        engine.store().delete_setting(&chat_mode_key(&old)).unwrap();
        assert_eq!(engine.chat_runtime_mode(&old), Ask);
    }
}

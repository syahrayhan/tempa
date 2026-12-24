//! What each permission mode answers on its own, and which of an agent's
//! session modes it selects. Permission rules are checked before any of this.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tempa_acp::{
    McpServerSpec, ModeOption, PermissionKind, PermissionOption, SessionConfig, ToolKind,
    path_in_folders,
};
use tempa_core::{ProjectId, ThreadId};

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::{InteractionMode, RuntimeMode};

/// What one tool call and its permission requests said it changes.
#[derive(Clone, Debug, Default)]
pub struct ToolChange {
    edit: bool,
    other_kind: bool,
    unreadable: bool,
    paths: BTreeSet<String>,
}

impl ToolChange {
    /// Adds what one message said. Nothing said earlier is ever taken back.
    pub fn add(&mut self, kind: Option<ToolKind>, paths: Option<&[String]>) {
        match kind {
            Some(ToolKind::Edit) => self.edit = true,
            Some(ToolKind::Other) | None => {}
            Some(_) => self.other_kind = true,
        }
        match paths {
            Some(paths) => self.paths.extend(paths.iter().cloned()),
            None => self.unreadable = true,
        }
    }

    /// A file edit, naming at least one path, all of them inside `cwd` or
    /// `extra` once resolved.
    pub fn is_edit_inside(&self, cwd: &Path, extra: &[PathBuf]) -> bool {
        self.edit
            && !self.other_kind
            && !self.unreadable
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
        let preset = tempa_acp::presets().iter().any(|p| p.id == provider);
        preset
            || !self
                .custom_providers()
                .is_ok_and(|list| list.iter().any(|c| c.id == provider))
    }
}

/// Tells Tempa's MCP server which chat's agent started it.
pub(crate) const CALLER_CHAT_ENV: &str = "TEMPA_CALLER_CHAT";

fn chat_mode_key(id: &ThreadId) -> String {
    format!("chat_mode:{id}")
}

impl Engine {
    /// The mode new chats of `project` start in: the project's own, else the
    /// one from Settings. Supervised when either can't be read.
    pub fn default_runtime_mode(&self, project: &ProjectId) -> RuntimeMode {
        match (self.project_defaults(project), self.settings()) {
            (Ok(own), Ok(settings)) => own.runtime_mode.unwrap_or(settings.runtime_mode),
            _ => RuntimeMode::ApprovalRequired,
        }
    }

    /// The mode `chat` runs in. A chat without one takes its project's default
    /// now and keeps it, so a later change of default never loosens it.
    pub fn chat_runtime_mode(&self, chat: &ThreadId) -> RuntimeMode {
        match self.store().get_setting(&chat_mode_key(chat)) {
            Ok(Some(id)) => RuntimeMode::from_id(&id),
            Ok(None) => {
                let Ok(Some(thread)) = self.store().get_thread(chat) else {
                    return RuntimeMode::ApprovalRequired;
                };
                let mode = self.default_runtime_mode(&thread.project_id);
                if let Err(error) = self.set_chat_runtime_mode(chat, mode) {
                    log::warn!("couldn't keep the chat's permission mode: {error}");
                }
                mode
            }
            Err(_) => RuntimeMode::ApprovalRequired,
        }
    }

    pub fn set_chat_runtime_mode(&self, chat: &ThreadId, mode: RuntimeMode) -> Result<()> {
        Ok(self.store().set_setting(&chat_mode_key(chat), mode.id())?)
    }

    /// Gives `chat` the mode of the chat it was started from.
    pub(crate) fn inherit_runtime_mode(&self, chat: &ThreadId, from: &ThreadId) -> Result<()> {
        self.set_chat_runtime_mode(chat, self.chat_runtime_mode(from))
    }

    /// Names `chat` to Tempa's own MCP server among `servers`, so chats its
    /// agent starts are no looser than it is.
    pub fn name_caller_chat(&self, servers: &mut [McpServerSpec], chat: &ThreadId) {
        let own = self.builtin_mcp();
        for server in servers.iter_mut().filter(|s| Some(&**s) == own.as_ref()) {
            server
                .env
                .push((CALLER_CHAT_ENV.to_owned(), chat.to_string()));
        }
    }
}

/// The mode ids `provider`'s adapter reports for `mode`, or `None` for an
/// agent whose ids Tempa does not know.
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
        (known.is_none() || mode == RuntimeMode::ApprovalRequired)
            .then(|| {
                modes.iter().find(|m| {
                    !(mode == RuntimeMode::ApprovalRequired && m.id == "auto")
                        && (says(mode, &m.id) || says(mode, &m.name))
                })
            })
            .flatten()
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
        change.add(kind, paths.as_deref());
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
            ("tempa-demo", Auto, &command, false),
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
        both.add(Some(ToolKind::Execute), Some(&[]));
        assert!(!both.is_edit_inside(&work, &[]));
        let mut unread = change(Some(ToolKind::Edit), Some(&["a.rs"]));
        unread.add(None, None);
        assert!(!unread.is_edit_inside(&work, &[]));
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
        // Only Tempa's own server is told who is asking.
        let own = McpServerSpec {
            name: "tempa".into(),
            command: "tempa".into(),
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
        for (provider, modes, mode, id) in [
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
}

//! Side chats (`/btw`): a quick question about a thread, answered by a
//! separate agent process while the thread's own agent keeps working.
//!
//! A side chat reads the thread as it stands when the question is asked, the
//! turn in progress included, but writes nothing: no run, no item, no session
//! and no handoff is stored, so the thread's history and the agent working on
//! it never see the side conversation. The side agent is asked nothing until
//! its session says it is in a read-only mode (see [`side_chat_gate`]), and
//! has every permission request except reading and searching turned down
//! (see [`side_chat_permission`]).

use std::collections::HashSet;
use std::path::Path;

use async_channel::Receiver;
use perihelion_acp::{
    AgentConnection, AgentEvent, ClientOptions, PermissionDecision, PermissionKind,
    PermissionOption, SessionConfig, ToolKind,
};
use perihelion_core::{HandoffStrategy, ItemId, ThreadId};
use perihelion_handoff::{
    BudgetInput, HandoffError, SelectInput, history_budget, select, token_cap_from_env,
};

use crate::engine::{AgentChoice, Engine};
use crate::error::Result;
use crate::permission_modes::{ModeStanding, mode_standing};
use crate::settings::{InteractionMode, RuntimeMode};
use crate::worktree_setup::with_env;

/// What the side agent is told before the thread and the first question.
/// (It avoids the words the mock agent reacts to, such as "edit".)
pub const SIDE_CHAT_RULES: &str = "[Side chat (/btw): the user is asking a quick side question about the thread below while its own agent keeps working on it in another session. Answer the question directly and briefly, from the thread and the code. This chat is read-only: do not create, change or delete files, do not run commands that change anything, and do not continue or redo the thread's task. Read or search files only when the answer needs it. Nothing said here goes back into the thread.]";

/// Heads the question in the first prompt of a side chat.
const QUESTION_HEADING: &str = "Side question:";

/// The tool kinds a side chat lets the agent use: they look, never change.
const READ_ONLY_KINDS: [ToolKind; 4] = [
    ToolKind::Read,
    ToolKind::Search,
    ToolKind::Think,
    ToolKind::Fetch,
];

impl Engine {
    /// Starts a separate agent process for a side chat about `thread_id`,
    /// working in `workdir` with the thread's `PERIHELION_*` variables, like
    /// [`Engine::connect_thread`].
    pub fn connect_side_chat(
        &self,
        thread_id: &ThreadId,
        choice: &AgentChoice,
        workdir: &Path,
    ) -> Result<(AgentConnection, Receiver<AgentEvent>)> {
        self.check_agent_on(thread_id, choice)?;
        let _use = self.use_folder(workdir)?;
        let options = ClientOptions {
            // Read-only, whatever mode the chat is in.
            asks_first: choice.provider == "opencode",
            ..ClientOptions::default()
        };
        let thread = self.thread_of(thread_id);
        let project = thread.as_ref().ok().map(|thread| thread.project_id.clone());
        let env = thread.and_then(|thread| self.worktree_env(&thread));
        match env {
            Ok(env) => self.connect_with(
                &with_env(choice, env),
                workdir,
                options,
                true,
                project.as_ref(),
                None,
            ),
            Err(error) => {
                log::warn!("starting the side chat without PERIHELION_* variables: {error}");
                self.connect_with(choice, workdir, options, true, project.as_ref(), None)
            }
        }
    }

    /// The first prompt of a side chat about `thread_id`: the side chat rules,
    /// the project context (rules, repository map, memories), the thread so
    /// far and `question`. Later questions of the same side chat go to the
    /// side agent as they are typed.
    ///
    /// The thread is read as it is now, including the run still in progress.
    /// Nothing is written: the thread, its sessions and its memory snapshots
    /// stay as they were.
    pub fn side_chat_prompt(&self, thread_id: &ThreadId, question: &str) -> Result<String> {
        let store = &self.inner.store;
        let thread = self.thread_of(thread_id)?;
        let workdir = self.workdir(&thread)?;
        let mut parts = vec![SIDE_CHAT_RULES.to_owned()];

        match self.context_preamble(&thread.project_id, &workdir, question) {
            Ok(preamble) if !preamble.text.is_empty() => parts.push(preamble.text),
            Ok(_) => {}
            Err(error) => log::warn!("side chat without the project context: {error}"),
        }

        // Every run so far, the running one included.
        let latest = self.next_ordinal(thread_id)?.saturating_sub(1);
        let first = self.context_start(thread_id)?;
        if latest >= first {
            let items = store.handoff_items(thread_id, first, latest)?;
            let window = thread
                .active_session_id
                .as_ref()
                .map(|id| store.get_session(id))
                .transpose()?
                .flatten()
                .and_then(|session| session.context_window);
            let budget_bytes = history_budget(&BudgetInput {
                model_context_window: window,
                used_tokens: None,
                max_tokens: None,
                auto_compact_threshold: None,
                native_context_estimate: 0,
                user_text: question,
                attachment_allowance: 0,
                token_cap: token_cap_from_env(),
            });
            let none = HashSet::<ItemId>::new();
            match select(&SelectInput {
                thread_id,
                items: &items,
                already_covered: &none,
                strategy: HandoffStrategy::FullThreadSummary,
                covered_runs: (first, latest),
                budget_bytes,
            }) {
                Ok(selection) if !selection.rendered.is_empty() => {
                    parts.push(selection.rendered);
                }
                Ok(_) => {}
                Err(HandoffError::BudgetExhausted) => {
                    log::warn!("the thread is too long to show the side chat; asking without it");
                }
            }
        }

        parts.push(format!("{QUESTION_HEADING}\n{}", question.trim()));
        Ok(parts.join("\n\n"))
    }
}

/// How a side chat answers a permission request for a tool call of `kind`:
/// reading, searching, thinking and fetching get the agent's "allow once"
/// option, anything else its "reject once" option (or a dismissal when it
/// offers none), so the side agent never changes the work tree.
pub fn side_chat_permission(
    kind: Option<ToolKind>,
    options: &[PermissionOption],
) -> PermissionDecision {
    let read_only = kind.is_some_and(|kind| READ_ONLY_KINDS.contains(&kind));
    let wanted: &[PermissionKind] = if read_only {
        &[PermissionKind::AllowOnce]
    } else {
        &[PermissionKind::RejectOnce, PermissionKind::RejectAlways]
    };
    wanted
        .iter()
        .find_map(|wanted| options.iter().find(|option| option.kind == *wanted))
        .map_or(PermissionDecision::Cancelled, |option| {
            PermissionDecision::Selected(option.id.clone())
        })
}

/// Whether a side chat lets a tool call of `kind` run.
pub fn side_chat_allows(kind: Option<ToolKind>) -> bool {
    kind.is_some_and(|kind| READ_ONLY_KINDS.contains(&kind))
}

/// What must happen before the side agent is asked anything.
#[derive(Debug, PartialEq, Eq)]
pub enum SideGate {
    Send,
    /// The session has to be in this mode first, and say so.
    Switch(String),
    /// It can't be confirmed read-only: nothing is sent.
    Refuse,
}

/// The gate of a chat in Supervised, with the side chat's read-only mode: a
/// mode the agent offers for it must be the one the session says it is in.
pub fn side_chat_gate(provider: &str, config: Option<&SessionConfig>) -> SideGate {
    let Some(config) = config.filter(|config| !config.available_modes.is_empty()) else {
        return SideGate::Send;
    };
    let current = config.current_mode_id.as_deref();
    match side_chat_mode(config) {
        Some(mode) if current == Some(mode.as_str()) => SideGate::Send,
        Some(mode) => SideGate::Switch(mode),
        None => {
            let standing = mode_standing(
                provider,
                RuntimeMode::ApprovalRequired,
                InteractionMode::Default,
                config,
                current,
            );
            match standing {
                ModeStanding::Within => SideGate::Send,
                _ => SideGate::Refuse,
            }
        }
    }
}

/// The session mode a side chat asks the agent for: a planning or read-only
/// mode when it has one, else the mode that asks before acting. ACP defines
/// no standard mode ids, so modes are matched by keyword in id and name.
pub fn side_chat_mode(config: &SessionConfig) -> Option<String> {
    let find = |words: &[&str]| {
        config
            .available_modes
            .iter()
            .find(|mode| {
                let id = mode.id.to_lowercase();
                let name = mode.name.to_lowercase();
                words
                    .iter()
                    .any(|word| id.contains(word) || name.contains(word))
            })
            .map(|mode| mode.id.clone())
    };
    find(&["plan"])
        .or_else(|| find(&["read-only", "readonly", "read only"]))
        .or_else(|| find(&["default", "ask", "approval"]))
}

#[cfg(test)]
mod tests {
    use perihelion_acp::ModeOption;

    use super::*;

    fn option(id: &str, kind: PermissionKind) -> PermissionOption {
        PermissionOption {
            id: id.to_owned(),
            label: id.to_owned(),
            kind,
        }
    }

    fn options() -> Vec<PermissionOption> {
        vec![
            option("allow", PermissionKind::AllowOnce),
            option("always", PermissionKind::AllowAlways),
            option("reject", PermissionKind::RejectOnce),
        ]
    }

    #[test]
    fn reading_is_allowed_once() {
        for kind in READ_ONLY_KINDS {
            assert_eq!(
                side_chat_permission(Some(kind), &options()),
                PermissionDecision::Selected("allow".into())
            );
        }
    }

    #[test]
    fn changes_and_unknown_calls_are_turned_down() {
        for kind in [
            Some(ToolKind::Edit),
            Some(ToolKind::Delete),
            Some(ToolKind::Move),
            Some(ToolKind::Execute),
            Some(ToolKind::SwitchMode),
            Some(ToolKind::Other),
            None,
        ] {
            assert_eq!(
                side_chat_permission(kind, &options()),
                PermissionDecision::Selected("reject".into()),
                "{kind:?}"
            );
            assert!(!side_chat_allows(kind));
        }
    }

    #[test]
    fn no_matching_option_dismisses_the_request() {
        let only_allow = [option("allow", PermissionKind::AllowOnce)];
        assert_eq!(
            side_chat_permission(Some(ToolKind::Edit), &only_allow),
            PermissionDecision::Cancelled
        );
        let only_reject_always = [option("never", PermissionKind::RejectAlways)];
        assert_eq!(
            side_chat_permission(Some(ToolKind::Execute), &only_reject_always),
            PermissionDecision::Selected("never".into())
        );
        assert_eq!(
            side_chat_permission(Some(ToolKind::Read), &only_reject_always),
            PermissionDecision::Cancelled
        );
    }

    fn config(modes: &[(&str, &str)]) -> SessionConfig {
        SessionConfig {
            available_modes: modes
                .iter()
                .map(|(id, name)| ModeOption {
                    id: (*id).to_owned(),
                    name: (*name).to_owned(),
                    description: None,
                })
                .collect(),
            ..SessionConfig::default()
        }
    }

    #[test]
    fn nothing_is_sent_until_the_session_is_confirmed_read_only() {
        let in_mode = |current: &str, modes: &[(&str, &str)]| SessionConfig {
            current_mode_id: Some(current.into()),
            ..config(modes)
        };
        let claude: &[(&str, &str)] = &[("default", "Default"), ("plan", "Plan")];
        for (current, modes, gate) in [
            ("plan", claude, SideGate::Send),
            ("default", claude, SideGate::Switch("plan".into())),
            ("yolo", &[("yolo", "YOLO")][..], SideGate::Refuse),
            ("agent", &[("agent", "Agent")][..], SideGate::Refuse),
        ] {
            let config = in_mode(current, modes);
            assert_eq!(
                side_chat_gate("cursor", Some(&config)),
                gate,
                "{current} {modes:?}"
            );
        }
        // An agent with no modes, as in a chat.
        assert_eq!(side_chat_gate("cursor", None), SideGate::Send);
        assert_eq!(side_chat_gate("cursor", Some(&config(&[]))), SideGate::Send);
    }

    #[test]
    fn the_side_chat_prefers_a_planning_or_read_only_mode() {
        let claude = config(&[
            ("default", "Default"),
            ("acceptEdits", "Accept Edits"),
            ("plan", "Plan Mode"),
            ("bypassPermissions", "Bypass Permissions"),
        ]);
        assert_eq!(side_chat_mode(&claude).as_deref(), Some("plan"));
        let codex = config(&[
            ("read-only", "Read Only"),
            ("auto", "Auto"),
            ("full-access", "Full Access"),
        ]);
        assert_eq!(side_chat_mode(&codex).as_deref(), Some("read-only"));
        let gemini = config(&[("yolo", "YOLO"), ("default", "Default")]);
        assert_eq!(side_chat_mode(&gemini).as_deref(), Some("default"));
        let mock = config(&[("approval-required", "Approval required"), ("auto", "Auto")]);
        assert_eq!(side_chat_mode(&mock).as_deref(), Some("approval-required"));
        assert_eq!(side_chat_mode(&config(&[("yolo", "YOLO")])), None);
    }
}

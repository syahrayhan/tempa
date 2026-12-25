//! Code-anchored memory and the context preamble.

use std::path::Path;

use perihelion_core::{
    Memory, MemoryFreshness, MemoryId, MemoryScope, ProjectId, ProviderSessionId, ThreadId, now_ms,
};
use perihelion_memory::{
    RepoMapOptions, anchor_for, build_repo_map, check_freshness, detect_anchor, load_rule_files,
    recall,
};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// Token budget of the repository map in the preamble.
const REPO_MAP_TOKENS: usize = 1_000;
/// Memories recalled into the preamble.
const RECALL_LIMIT: usize = 8;
/// Label for recalled memories whose code changed.
const STALE_LABEL: &str = "(needs verification: code changed)";
/// Characters of a memory shown to the agent and the UI.
const MEMORY_CHARS: usize = 500;

/// `text` trimmed and cut to [`MEMORY_CHARS`] characters (at a character
/// boundary), with `…` appended when something was cut.
fn truncate_memory_text(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(MEMORY_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// One bullet for a memory in the agent's prompt.
fn memory_line(memory: &Memory) -> String {
    let mut line = String::from("- ");
    if let Some(anchor) = &memory.anchor {
        match &anchor.symbol {
            Some(symbol) => line.push_str(&format!("[{}::{symbol}] ", anchor.path)),
            None => line.push_str(&format!("[{}] ", anchor.path)),
        }
    }
    line.push_str(&truncate_memory_text(&memory.text));
    if memory.freshness == MemoryFreshness::Stale {
        line.push(' ');
        line.push_str(STALE_LABEL);
    }
    line
}

/// A memory that went into a prompt, as shown on the user's message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsedMemory {
    pub id: MemoryId,
    /// The memory text, cut to 500 characters.
    pub text: String,
    pub anchor_path: Option<String>,
    /// The anchored code changed since the memory was written or verified.
    pub stale: bool,
}

impl From<&Memory> for UsedMemory {
    fn from(memory: &Memory) -> Self {
        UsedMemory {
            id: memory.id.clone(),
            text: truncate_memory_text(&memory.text),
            anchor_path: memory.anchor.as_ref().map(|a| a.path.clone()),
            stale: memory.freshness == MemoryFreshness::Stale,
        }
    }
}

/// What a provider session without history learns before the user's prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextPreamble {
    /// The text to put in front of the prompt. Empty when there is nothing
    /// to say (no rule files, no source files, no matching memories).
    pub text: String,
    /// Paths of the rule files included, relative to the work directory.
    pub rule_files: Vec<String>,
    /// Estimated tokens of the repository map.
    pub repo_map_tokens: usize,
    /// Memories included.
    pub memories_included: usize,
    /// How many of the included memories are labelled as needing verification.
    pub stale_memories: usize,
    /// The memories included, in prompt order.
    pub memories: Vec<UsedMemory>,
}

impl Engine {
    /// Stores a memory for `project_id`. With an `anchor` (path relative to
    /// the project root, and optionally a symbol) the memory is tied to that
    /// code and goes stale when the code changes; `Fresh` at creation.
    /// `MemoryScope::User` memories belong to no project and apply everywhere.
    /// A branch-scoped memory records the source thread's branch, or the
    /// project root's current branch.
    ///
    /// Without an `anchor`, the first existing file the text mentions (such as
    /// `src/lib.rs` or `src/lib.rs::add`) becomes the anchor.
    ///
    /// Fails when the anchored file or symbol does not exist.
    pub fn add_memory(
        &self,
        project_id: &ProjectId,
        text: &str,
        anchor: Option<(&str, Option<&str>)>,
        scope: MemoryScope,
        source_thread: Option<&ThreadId>,
    ) -> Result<Memory> {
        let project = self.project_of(project_id)?;
        self.add_memory_in(
            project_id,
            Path::new(&project.root_path),
            text,
            anchor,
            scope,
            source_thread,
        )
    }

    /// Like [`Engine::add_memory`], but anchors against the code in `root`
    /// instead of the project folder. Pass a thread's working directory so the
    /// anchor matches the checkout that [`Engine::memories`] later checks it
    /// against.
    pub fn add_memory_in(
        &self,
        project_id: &ProjectId,
        root: &Path,
        text: &str,
        anchor: Option<(&str, Option<&str>)>,
        scope: MemoryScope,
        source_thread: Option<&ThreadId>,
    ) -> Result<Memory> {
        let project = self.project_of(project_id)?;
        let anchor = match anchor {
            Some((path, symbol)) => Some(anchor_for(root, path, symbol)?),
            None => detect_anchor(root, text),
        };
        let branch = if scope == MemoryScope::Branch {
            let from_thread = match source_thread {
                Some(id) => self.thread_of(id)?.branch,
                None => None,
            };
            from_thread.or_else(|| {
                perihelion_git::Repo::discover(root)
                    .ok()
                    .and_then(|repo| repo.current_branch().ok().flatten())
            })
        } else {
            None
        };
        let memory = Memory {
            id: MemoryId::generate(),
            project_id: (scope != MemoryScope::User).then(|| project.id.clone()),
            scope,
            branch,
            text: text.to_owned(),
            freshness: if anchor.is_some() {
                MemoryFreshness::Fresh
            } else {
                MemoryFreshness::Unanchored
            },
            anchor,
            supersedes: None,
            source_thread_id: source_thread.cloned(),
            created_at: now_ms(),
            verified_at: None,
        };
        self.inner.store.insert_memory(&memory)?;
        Ok(memory)
    }

    /// The memories that apply to `project_id`, newest first, with their
    /// freshness computed against `workdir`, not persisted on read: two
    /// checkouts of one project would otherwise overwrite each other's result
    /// on every read.
    pub fn memories(&self, project_id: &ProjectId, workdir: &Path) -> Result<Vec<Memory>> {
        let mut memories = self.inner.store.list_memories(Some(project_id))?;
        for memory in &mut memories {
            memory.freshness = check_freshness(workdir, memory);
        }
        Ok(memories)
    }

    /// Rewrites a memory's text. Unchanged text is a no-op. If the new text
    /// mentions a file in `workdir`, the memory anchors to it as `Fresh`;
    /// otherwise an existing anchor (and its hash) is kept intact so a typo
    /// fix does not silently clear `Stale` or resurrect an `Orphaned` note.
    /// Running sessions get the edited note on their next turn.
    ///
    /// Fails when `text` is blank or the memory does not exist.
    pub fn update_memory(&self, id: &MemoryId, text: &str, workdir: &Path) -> Result<Memory> {
        let text = text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("a memory needs some text".to_owned()));
        }
        let store = &self.inner.store;
        let old = self.find_memory(id)?;
        if text == old.text {
            return Ok(old);
        }
        let (anchor, freshness, verified_at) = match (detect_anchor(workdir, text), &old.anchor) {
            (Some(detected), Some(prev))
                if detected.path == prev.path
                    && (detected.symbol == prev.symbol || detected.symbol.is_none()) =>
            {
                let freshness = check_freshness(workdir, &old);
                let verified_at = old.verified_at.unwrap_or(old.created_at);
                (Some(prev.clone()), freshness, verified_at)
            }
            (Some(detected), _) => (Some(detected), MemoryFreshness::Fresh, now_ms()),
            (None, Some(prev)) => {
                let freshness = check_freshness(workdir, &old);
                let verified_at = old.verified_at.unwrap_or(old.created_at);
                (Some(prev.clone()), freshness, verified_at)
            }
            (None, None) => (None, MemoryFreshness::Unanchored, now_ms()),
        };
        store.update_memory(id, text, anchor.as_ref(), freshness, verified_at)?;
        self.forget_injected(id);
        self.find_memory(id)
    }

    fn find_memory(&self, id: &MemoryId) -> Result<Memory> {
        self.inner
            .store
            .list_memories(None)?
            .into_iter()
            .find(|m| &m.id == id)
            .ok_or_else(|| Error::not_found("memory", id))
    }

    /// Re-anchors the memory to the code currently in `workdir`, marks it
    /// `Fresh` and records the verification time. A memory without an anchor
    /// only gets the verification time.
    ///
    /// Fails when the anchored file or symbol no longer exists.
    pub fn verify_memory(&self, memory_id: &MemoryId, workdir: &Path) -> Result<Memory> {
        let store = &self.inner.store;
        let memory = self.find_memory(memory_id)?;
        let verified_at = Some(now_ms());
        match &memory.anchor {
            Some(anchor) => {
                let current = anchor_for(workdir, &anchor.path, anchor.symbol.as_deref())?;
                store.update_memory_freshness(
                    memory_id,
                    MemoryFreshness::Fresh,
                    verified_at,
                    Some(&current.ast_hash),
                )?;
            }
            None => store.update_memory_freshness(
                memory_id,
                MemoryFreshness::Unanchored,
                verified_at,
                None,
            )?,
        }
        self.find_memory(memory_id)
    }

    /// Deletes a memory.
    pub fn forget_memory(&self, memory_id: &MemoryId) -> Result<()> {
        if self.inner.store.delete_memory(memory_id)? {
            self.forget_injected(memory_id);
            Ok(())
        } else {
            Err(Error::not_found("memory", memory_id))
        }
    }

    /// Builds the text a provider session without history needs: the project's
    /// rule files, a repository map (about 1000 tokens) and the memories that
    /// match `query` (at most 8; stale ones are labelled
    /// `(needs verification: code changed)`).
    pub fn context_preamble(
        &self,
        project_id: &ProjectId,
        workdir: &Path,
        query: &str,
    ) -> Result<ContextPreamble> {
        self.context_preamble_with_snapshot(project_id, workdir, query)
            .map(|(preamble, _)| preamble)
    }

    /// Same as [`Self::context_preamble`], plus the `(id, fingerprint)`
    /// snapshot of every current project memory so subsequent live turns send
    /// only notes created or edited after this session began.
    pub(crate) fn context_preamble_with_snapshot(
        &self,
        project_id: &ProjectId,
        workdir: &Path,
        query: &str,
    ) -> Result<(ContextPreamble, Vec<(MemoryId, u64)>)> {
        let rules = load_rule_files(workdir);
        let map = build_repo_map(
            workdir,
            &RepoMapOptions {
                token_budget: REPO_MAP_TOKENS,
                ..RepoMapOptions::default()
            },
        )?;
        let memories = self.memories(project_id, workdir)?;
        let snapshot: Vec<(MemoryId, u64)> = memories
            .iter()
            .map(|m| (m.id.clone(), memory_fingerprint(m)))
            .collect();
        let recalled = recall(&memories, query, RECALL_LIMIT);
        let stale_memories = recalled
            .iter()
            .filter(|m| m.freshness == MemoryFreshness::Stale)
            .count();

        let mut sections = Vec::new();
        if !rules.is_empty() {
            let mut section = String::from("### Project rules");
            for rule in &rules {
                section.push_str(&format!("\n\n#### {}\n{}", rule.path, rule.text.trim_end()));
            }
            sections.push(section);
        }
        if !map.text.trim().is_empty() {
            sections.push(format!("### Repository map\n{}", map.text.trim_end()));
        }
        if !recalled.is_empty() {
            let mut section = String::from("### Remembered notes");
            for memory in &recalled {
                section.push('\n');
                section.push_str(&memory_line(memory));
            }
            sections.push(section);
        }
        let text = if sections.is_empty() {
            String::new()
        } else {
            format!(
                "## Project context provided by Perihelion\n\n{}",
                sections.join("\n\n")
            )
        };
        let preamble = ContextPreamble {
            text,
            rule_files: rules.into_iter().map(|r| r.path).collect(),
            repo_map_tokens: map.tokens,
            memories_included: recalled.len(),
            stale_memories,
            memories: recalled.iter().map(|m| UsedMemory::from(*m)).collect(),
        };
        Ok((preamble, snapshot))
    }

    /// Notes created or edited since `session_id`'s last snapshot (excluding
    /// orphaned notes). Returns the delta block, the `UsedMemory` list for the
    /// UI, and the `(id, fingerprint)` entries to record once the turn commits.
    pub(crate) fn memory_delta(
        &self,
        project_id: &ProjectId,
        workdir: &Path,
        session_id: &ProviderSessionId,
        query: &str,
    ) -> Result<MemoryDelta> {
        let memories = self.memories(project_id, workdir)?;
        let seen = self.injected_for(session_id);
        let changed: Vec<Memory> = memories
            .into_iter()
            .filter(|m| seen.get(&m.id) != Some(&memory_fingerprint(m)))
            .collect();
        let recalled = recall(&changed, query, RECALL_LIMIT);
        if recalled.is_empty() {
            return Ok(MemoryDelta::default());
        }
        let lines: Vec<String> = recalled.iter().map(|m| memory_line(m)).collect();
        let text = format!("[Project memory updated]\n{}", lines.join("\n"));
        let used = recalled.iter().map(|m| UsedMemory::from(*m)).collect();
        let recorded = recalled
            .iter()
            .map(|m| (m.id.clone(), memory_fingerprint(m)))
            .collect();
        Ok(MemoryDelta {
            text,
            used,
            recorded,
        })
    }
}

#[derive(Default)]
pub(crate) struct MemoryDelta {
    pub(crate) text: String,
    pub(crate) used: Vec<UsedMemory>,
    pub(crate) recorded: Vec<(MemoryId, u64)>,
}

/// Deterministic content fingerprint for change detection across turns.
/// Includes text and anchor identity so an edit always changes the fingerprint
/// even within the same millisecond, preventing lost-update races.
pub(crate) fn memory_fingerprint(memory: &Memory) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(PRIME);
    };
    mix(memory.text.as_bytes());
    if let Some(anchor) = &memory.anchor {
        mix(anchor.path.as_bytes());
        if let Some(symbol) = &anchor.symbol {
            mix(symbol.as_bytes());
        }
        mix(anchor.ast_hash.as_bytes());
    }
    hash
}

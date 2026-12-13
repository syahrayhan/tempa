//! Code-anchored memory and the context preamble.

use std::path::Path;

use tempa_core::{Memory, MemoryFreshness, MemoryId, MemoryScope, ProjectId, ThreadId, now_ms};
use tempa_memory::{
    RepoMapOptions, anchor_for, build_repo_map, check_freshness, load_rule_files, recall,
};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// Token budget of the repository map in the preamble.
const REPO_MAP_TOKENS: usize = 1_000;
/// Memories recalled into the preamble.
const RECALL_LIMIT: usize = 8;
/// Label for recalled memories whose code changed.
const STALE_LABEL: &str = "(needs verification: code changed)";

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
}

impl Engine {
    /// Stores a memory for `project_id`. With an `anchor` (path relative to
    /// the project root, and optionally a symbol) the memory is tied to that
    /// code and goes stale when the code changes; `Fresh` at creation.
    /// `MemoryScope::User` memories belong to no project and apply everywhere.
    /// A branch-scoped memory records the source thread's branch, or the
    /// project root's current branch.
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
        let anchor = anchor
            .map(|(path, symbol)| anchor_for(root, path, symbol))
            .transpose()?;
        let branch = if scope == MemoryScope::Branch {
            let from_thread = match source_thread {
                Some(id) => self.thread_of(id)?.branch,
                None => None,
            };
            from_thread.or_else(|| {
                tempa_git::Repo::discover(root)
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
    /// freshness re-checked against the code in `workdir`. Changed freshness
    /// is saved.
    pub fn memories(&self, project_id: &ProjectId, workdir: &Path) -> Result<Vec<Memory>> {
        let mut memories = self.inner.store.list_memories(Some(project_id))?;
        for memory in &mut memories {
            let current = check_freshness(workdir, memory);
            if current != memory.freshness {
                self.inner
                    .store
                    .update_memory_freshness(&memory.id, current, None, None)?;
                memory.freshness = current;
            }
        }
        Ok(memories)
    }

    /// Re-anchors the memory to the code currently in `workdir`, marks it
    /// `Fresh` and records the verification time. A memory without an anchor
    /// only gets the verification time.
    ///
    /// Fails when the anchored file or symbol no longer exists.
    pub fn verify_memory(&self, memory_id: &MemoryId, workdir: &Path) -> Result<Memory> {
        let store = &self.inner.store;
        let memory = store
            .list_memories(None)?
            .into_iter()
            .find(|m| &m.id == memory_id)
            .ok_or_else(|| Error::not_found("memory", memory_id))?;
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
        store
            .list_memories(None)?
            .into_iter()
            .find(|m| &m.id == memory_id)
            .ok_or_else(|| Error::not_found("memory", memory_id))
    }

    /// Deletes a memory.
    pub fn forget_memory(&self, memory_id: &MemoryId) -> Result<()> {
        if self.inner.store.delete_memory(memory_id)? {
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
        let rules = load_rule_files(workdir);
        let map = build_repo_map(
            workdir,
            &RepoMapOptions {
                token_budget: REPO_MAP_TOKENS,
                ..RepoMapOptions::default()
            },
        )?;
        let memories = self.memories(project_id, workdir)?;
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
                section.push_str("\n- ");
                section.push_str(memory.text.trim());
                if let Some(anchor) = &memory.anchor {
                    match &anchor.symbol {
                        Some(symbol) => section.push_str(&format!(" [{}::{symbol}]", anchor.path)),
                        None => section.push_str(&format!(" [{}]", anchor.path)),
                    }
                }
                if memory.freshness == MemoryFreshness::Stale {
                    section.push(' ');
                    section.push_str(STALE_LABEL);
                }
            }
            sections.push(section);
        }
        let text = if sections.is_empty() {
            String::new()
        } else {
            format!(
                "## Project context provided by Tempa\n\n{}",
                sections.join("\n\n")
            )
        };
        Ok(ContextPreamble {
            text,
            rule_files: rules.into_iter().map(|r| r.path).collect(),
            repo_map_tokens: map.tokens,
            memories_included: recalled.len(),
            stale_memories,
        })
    }
}

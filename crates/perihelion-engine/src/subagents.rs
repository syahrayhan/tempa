//! What the app asks about an agent's own subagents. The turn recorder writes
//! them, see `recorder/subagents.rs`.

use std::collections::HashMap;

use perihelion_core::ThreadId;
use perihelion_store::Subagent;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::recorder::SUBAGENT_DETAIL;

impl Engine {
    /// What is kept of the chat `id`, when it is a subagent: read only.
    pub fn subagent(&self, id: &ThreadId) -> Result<Option<Subagent>> {
        Ok(self.inner.store.subagent(id)?)
    }

    /// The subagents of the chat `parent`, oldest first, without those only
    /// rewound turns started.
    pub fn subagents_of(&self, parent: &ThreadId) -> Result<Vec<Subagent>> {
        let store = &self.inner.store;
        Ok(store.shown_subagents_of(parent, SUBAGENT_DETAIL)?)
    }

    /// How many subagents of each chat are at work.
    pub fn running_subagents(&self) -> Result<HashMap<ThreadId, usize>> {
        Ok(self.inner.store.running_subagents()?)
    }

    /// Refuses a message to a subagent's chat: its parent's agent runs it.
    pub(crate) fn refuse_subagent(&self, id: &ThreadId) -> Result<()> {
        if self.inner.store.subagent(id)?.is_some() {
            return Err(Error::Invalid(
                "This subagent is read-only. Message the parent thread instead.".into(),
            ));
        }
        Ok(())
    }
}

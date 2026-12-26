//! What Settings say about the source hosts beside GitHub's own accounts.

use perihelion_git::{SourceHosts, set_source_hosts};

use crate::Engine;

impl Engine {
    /// Hands the choices to the calls `perihelion-git` makes. Only the app's own engine does:
    /// from then on `fj` and `gt` are asked who they are signed in to.
    pub(crate) fn apply_source_hosts(&self) {
        set_source_hosts(Some(SourceHosts::default()));
    }
}

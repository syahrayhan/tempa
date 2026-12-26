//! What Settings say about the source hosts beside GitHub's own accounts.

use perihelion_git::{SourceHosts, set_source_hosts};

use crate::Engine;

impl Engine {
    /// Hands the choices to the calls `perihelion-git` makes, and forgets the sign-ins found
    /// so far. Only the app itself calls it: from then on `fj` and `gt` are asked who they are
    /// signed in to.
    pub fn apply_source_hosts(&self) {
        let off = match self.settings() {
            Ok(settings) => settings.source_hosts_off,
            Err(error) => {
                log::warn!("reading which source hosts are off failed: {error}");
                return;
            }
        };
        set_source_hosts(Some(SourceHosts { off }));
    }
}

//! Removing the storage of browser profiles that were removed. WebKit refuses while a page still
//! uses one, so it is tried again, also at the next start.

use std::time::Duration;

use gpui_kit::Context;
use perihelion_engine::AppSettings;

use super::Workspace;
use crate::browser_view::data_store;

/// The setting that holds the removed profiles whose storage is still to be removed.
const SETTING: &str = "browser_stores_to_remove";
/// How long to wait before each try, the first for the profile's pages to close.
const WAITS: [u64; 3] = [2, 10, 30];

impl Workspace {
    fn stores_to_remove(&self) -> Vec<String> {
        self.engine
            .store()
            .get_setting(SETTING)
            .ok()
            .flatten()
            .and_then(|list| serde_json::from_str(&list).ok())
            .unwrap_or_default()
    }

    fn set_stores_to_remove(&mut self, ids: &[String]) {
        let list = serde_json::to_string(ids).unwrap_or_default();
        if let Err(error) = self.engine.store().set_setting(SETTING, &list) {
            self.fail("Couldn't note a browser profile to delete", error);
        }
    }

    /// Notes the profiles `settings` no longer has, before anything else can go wrong with
    /// them, and removes their storage.
    pub(super) fn note_removed_profiles(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        let removed: Vec<String> = self
            .settings
            .browser_profiles
            .iter()
            .filter(|old| !settings.browser_profiles.iter().any(|new| new.id == old.id))
            .map(|profile| profile.id.clone())
            .collect();
        if removed.is_empty() {
            return;
        }
        let mut ids = self.stores_to_remove();
        ids.extend(removed.iter().cloned());
        self.set_stores_to_remove(&ids);
        for id in removed {
            self.remove_store(id, cx);
        }
    }

    /// What an earlier run could not remove.
    pub(super) fn remove_left_stores(&mut self, cx: &mut Context<Self>) {
        for id in self.stores_to_remove() {
            // Never the storage of a profile the user still has.
            if !self.settings.browser_profiles.iter().any(|p| p.id == id) {
                self.remove_store(id, cx);
            }
        }
    }

    fn remove_store(&mut self, id: String, cx: &mut Context<Self>) {
        // A built-in profile has no store of its own: this would empty the shared one.
        if perihelion_engine::profile_store_id(&id).is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut failure = None;
            for wait in WAITS {
                cx.background_executor()
                    .timer(Duration::from_secs(wait))
                    .await;
                // Only the main thread has WebKit, which the tests' threads are not.
                let Some(mtm) = objc2::MainThreadMarker::new() else {
                    return;
                };
                let (cleared, clearing) = async_channel::bounded(1);
                data_store::clear(&id, mtm, move || {
                    let _ = cleared.try_send(());
                });
                if clearing.recv().await.is_err() {
                    return;
                }
                let (forgotten, forgetting) = async_channel::bounded(1);
                data_store::forget(&id, mtm, move |error| {
                    let _ = forgotten.try_send(error);
                });
                failure = match forgetting.recv().await {
                    Ok(failure) => failure,
                    Err(_) => return,
                };
                if failure.is_none() {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| match failure {
                None => {
                    let mut ids = this.stores_to_remove();
                    ids.retain(|other| *other != id);
                    this.set_stores_to_remove(&ids);
                }
                Some(error) => {
                    this.notice = Some(
                        format!(
                            "Couldn't delete the storage of a removed browser profile: {error}. \
                             Perihelion tries again at the next start."
                        )
                        .into(),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, px, size};
    use perihelion_engine::Engine;

    use super::*;

    #[gpui_kit::test]
    fn a_removed_profile_is_noted_until_its_storage_is_gone(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        cx.update(gpui_kit::init);
        let engine = Engine::in_memory(data.path()).unwrap();
        let mut settings = engine.settings().unwrap();
        let work = settings.add_browser_profile("Work").unwrap();
        engine
            .update_settings(|saved| *saved = settings.clone())
            .unwrap();
        let mut owner = None;
        let frame = cx.open_window(size(px(900.), px(700.)), |window, app| {
            let view = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let workspace = owner.unwrap();
        cx.update_window(frame.into(), |_, _, app| {
            workspace.update(app, |workspace, cx| {
                assert!(workspace.stores_to_remove().is_empty());
                settings.remove_browser_profile(&work);
                workspace.apply_settings(settings.clone(), cx);
                assert_eq!(workspace.stores_to_remove(), [work.as_str()]);
            });
        })
        .unwrap();
        cx.run_until_parked();
    }
}

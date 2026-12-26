//! Browser profiles: adding, importing into, clearing and removing them.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{ButtonVariant, ButtonVariants as _},
    dialog::DialogButtonProps,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, Subscription, Task, Window, div,
};
use perihelion_engine::{
    DEFAULT_PROFILE, INCOGNITO_PROFILE, ImportSource, MAX_BROWSER_PROFILES, SourceProfile,
};

use super::{Look, SettingsView, setting_row};
use crate::motion::Button;

const PROFILE_LIMIT: &str =
    "You've reached the profile limit. Delete a profile or import into an existing one.";

#[derive(Default)]
pub(super) struct ProfilesUi {
    adding: bool,
    /// The browsers found, once looked for.
    sources: Option<Vec<ImportSource>>,
    /// A browser with several profiles, asking which.
    choosing: Option<ImportSource>,
    renaming: Option<(String, Entity<InputState>, Subscription)>,
    /// What the last import, clear or removal came to.
    note: Option<SharedString>,
    busy: bool,
    /// Kept so it runs; replaced by the next request.
    task: Option<Task<()>>,
}

impl SettingsView {
    pub(super) fn browser_profile_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let ui = &self.browser_profiles;
        let add = Button::new("browser-profile-add")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label("Add profile")
            .toggled(ui.adding)
            .disabled(ui.busy)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_add_profile(cx)));
        let mut rows = vec![setting_row(
            look,
            "Browser profiles",
            Some(ui.note.clone().unwrap_or_else(|| {
                "Profiles separate cookies and logins. Incognito data is cleared when the \
                     app closes."
                    .into()
            })),
            add,
        )];
        if ui.adding {
            rows.push(self.add_profile_panel(look, cx));
        }
        let default = self.settings.browser_default_profile_id().to_owned();
        for profile in self.settings.browser_profile_list() {
            if profile.id == INCOGNITO_PROFILE {
                continue;
            }
            rows.push(self.profile_row(look, profile.id, profile.name, &default, cx));
        }
        rows
    }

    fn profile_row(
        &self,
        look: &Look,
        id: String,
        name: String,
        default: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_default = id == default;
        let renaming = self
            .browser_profiles
            .renaming
            .as_ref()
            .filter(|(renamed, ..)| *renamed == id)
            .map(|(_, input, _)| input.clone());
        let title = match renaming {
            Some(input) => div()
                .w(gpui_kit::px(220.))
                .child(Input::new(&input).small().aria_label("Profile name"))
                .into_any_element(),
            None => div().text_sm().child(name.clone()).into_any_element(),
        };
        let view = cx.weak_entity();
        let (menu_id, menu_name) = (id.clone(), name.clone());
        let options = Button::new(SharedString::from(format!("browser-profile-options-{id}")))
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .accessibility_label(format!("{name} options"))
            .disabled(self.browser_profiles.busy)
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str,
                            run: fn(&mut Self, String, String, &mut Window, &mut Context<Self>)| {
                    let (view, id, name) = (view.clone(), menu_id.clone(), menu_name.clone());
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            run(this, id.clone(), name.clone(), window, cx)
                        });
                    })
                };
                let menu = menu.item(
                    item("Set as default", |this, id, _, _, cx| {
                        this.set(cx, |s| s.browser_default_profile = id);
                    })
                    .disabled(is_default),
                );
                let built_in = menu_id == DEFAULT_PROFILE;
                let menu = match built_in {
                    true => menu,
                    false => menu.item(item("Rename", Self::rename_profile)),
                };
                let menu = menu.item(item("Clear cookies and cache", |this, id, name, _, cx| {
                    this.clear_profile(id, name, cx)
                }));
                match built_in {
                    true => menu,
                    false => menu.item(item(
                        "Remove profile and data",
                        Self::confirm_remove_profile,
                    )),
                }
            });
        h_flex()
            .px_4()
            .py_2()
            .gap_2()
            .items_center()
            .child(title)
            .children(is_default.then(|| {
                div()
                    .px_1p5()
                    .rounded(look.radius)
                    .border_1()
                    .border_color(look.border)
                    .text_xs()
                    .text_color(look.muted)
                    .child("Default")
            }))
            .child(div().flex_1())
            .child(options)
            .into_any_element()
    }

    fn add_profile_panel(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let ui = &self.browser_profiles;
        let full = self.settings.browser_profiles.len() >= MAX_BROWSER_PROFILES;
        let choice = |id: SharedString, label: SharedString| {
            Button::new(id).ghost().small().w_full().label(label)
        };
        let muted = |text: &'static str| div().text_xs().text_color(look.muted).child(text);
        let mut panel = v_flex()
            .id("browser-profile-add-panel")
            .px_4()
            .py_2()
            .gap_1();
        if let Some(source) = &ui.choosing {
            panel = panel.child(muted("Choose a profile to import"));
            for (index, profile) in source.profiles.iter().enumerate() {
                let (source, profile) = (source.clone(), profile.clone());
                panel = panel.child(
                    choice(
                        format!("browser-import-profile-{index}").into(),
                        profile.name.clone().into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.import_profile(source.clone(), profile.clone(), cx);
                    })),
                );
            }
            return panel.into_any_element();
        }
        panel = panel
            .child(
                choice("browser-profile-blank".into(), "Blank profile".into())
                    .disabled(full)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.browser_profiles.adding = false;
                        this.set(cx, |s| {
                            s.add_browser_profile("New profile");
                        });
                    })),
            )
            .children(full.then(|| muted("You've reached the profile limit")))
            .child(muted("Import from"));
        match &ui.sources {
            None => panel = panel.child(muted("Looking for browsers…")),
            Some(sources) if sources.is_empty() => {
                panel = panel.child(muted("No supported browsers found"));
            }
            Some(sources) => {
                for source in sources {
                    let chosen = source.clone();
                    panel = panel.child(
                        choice(
                            format!("browser-import-{}", source.name).into(),
                            source.name.into(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match &chosen.profiles[..] {
                                [only] => {
                                    this.import_profile(chosen.clone(), only.clone(), cx);
                                }
                                _ => this.browser_profiles.choosing = Some(chosen.clone()),
                            }
                            cx.notify();
                        })),
                    );
                }
            }
        }
        panel.into_any_element()
    }

    /// Other browsers are looked for only when the user opens the list.
    fn toggle_add_profile(&mut self, cx: &mut Context<Self>) {
        let ui = &mut self.browser_profiles;
        ui.adding = !ui.adding;
        ui.choosing = None;
        ui.sources = None;
        ui.note = None;
        if ui.adding {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let found = cx.background_spawn(async move {
                home.map(|home| perihelion_engine::import_sources(&home))
                    .unwrap_or_default()
            });
            ui.task = Some(cx.spawn(async move |this, cx| {
                let found = found.await;
                let _ = this.update(cx, |this, cx| {
                    this.browser_profiles.sources = Some(found);
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    fn import_profile(
        &mut self,
        source: ImportSource,
        profile: SourceProfile,
        cx: &mut Context<Self>,
    ) {
        use crate::browser_view::data_store;

        if self.settings.browser_profiles.len() >= MAX_BROWSER_PROFILES {
            return self.profile_note(PROFILE_LIMIT, cx);
        }
        let ui = &mut self.browser_profiles;
        ui.adding = false;
        ui.choosing = None;
        ui.busy = true;
        ui.note = Some(format!("Importing from {}…", source.name).into());
        let engine = source.engine;
        let read = cx.background_spawn(async move {
            perihelion_engine::read_browser_cookies(
                engine,
                &profile,
                perihelion_engine::browser_keychain_secret,
            )
        });
        ui.task = Some(cx.spawn(async move |this, cx| {
            let read = read.await;
            let (stored, written) = async_channel::bounded(1);
            let mut skipped = 0;
            let started = this.update(cx, |this, cx| {
                let read = match read {
                    Ok(read) if read.cookies.is_empty() => {
                        this.profile_note("That browser profile has no cookies to import.", cx);
                        return false;
                    }
                    Ok(read) => read,
                    Err(error) => {
                        this.profile_note(error, cx);
                        return false;
                    }
                };
                skipped = read.skipped;
                let mut id = None;
                this.set(cx, |s| id = s.add_browser_profile(source.name));
                let Some(id) = id else {
                    this.profile_note(PROFILE_LIMIT, cx);
                    return false;
                };
                let set = objc2::MainThreadMarker::new().is_some_and(|mtm| {
                    data_store::set_cookies(&id, &read.cookies, mtm, move |written| {
                        let _ = stored.try_send(written);
                    })
                });
                if !set {
                    this.set(cx, |s| s.remove_browser_profile(&id));
                    this.profile_note("Separate browser profiles need macOS 14 or later.", cx);
                }
                set
            });
            if !matches!(started, Ok(true)) {
                return;
            }
            if let Ok(written) = written.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.profile_note(
                        imported_note(written.stored, written.sent, skipped + written.refused),
                        cx,
                    );
                });
            }
        }));
    }

    #[cfg(not(target_os = "macos"))]
    fn import_profile(&mut self, _: ImportSource, _: SourceProfile, cx: &mut Context<Self>) {
        self.profile_note("Importing needs the built-in browser, on macOS.", cx);
    }

    /// Shows what became of the last request and frees the controls.
    fn profile_note(&mut self, note: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.browser_profiles.note = Some(note.into());
        self.browser_profiles.busy = false;
        cx.notify();
    }

    fn rename_profile(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let renamed = id.clone();
        let subscription = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            if this.browser_profiles.renaming.take().is_some() {
                let name = input.read(cx).value().to_string();
                this.set(cx, |s| s.rename_browser_profile(&renamed, &name));
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.browser_profiles.renaming = Some((id, input, subscription));
        cx.notify();
    }

    /// Deletes a profile's cookies, cache and storage, then calls `then`.
    fn delete_profile_data(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        #[cfg(target_os = "macos")]
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            let (cleared, done) = async_channel::bounded(1);
            self.browser_profiles.busy = true;
            crate::browser_view::data_store::clear(&id, mtm, move || {
                let _ = cleared.try_send(());
            });
            self.browser_profiles.task = Some(cx.spawn(async move |this, cx| {
                if done.recv().await.is_ok() {
                    let _ = this.update(cx, then);
                }
            }));
            return cx.notify();
        }
        let _ = (id, then);
        self.profile_note("Profile data could not be deleted. Try again.", cx);
    }

    fn clear_profile(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        self.delete_profile_data(id, cx, move |this, cx| {
            this.profile_note(format!("Cleared {name}'s cookies and cache"), cx);
        });
    }

    fn confirm_remove_profile(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let view = cx.weak_entity();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let (view, id) = (view.clone(), id.clone());
            alert
                .title(format!("Remove “{name}”?"))
                .description(
                    "Its cookies and logins are deleted. A page open in this profile moves to \
                     the default profile.",
                )
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Remove profile and data")
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.remove_profile(id.clone(), cx));
                    true
                })
        });
    }

    /// The data goes first: a profile whose data stays is still listed.
    fn remove_profile(&mut self, id: String, cx: &mut Context<Self>) {
        self.delete_profile_data(id.clone(), cx, move |this, cx| {
            this.set(cx, |s| s.remove_browser_profile(&id));
            this.browser_profiles.busy = false;
            #[cfg(target_os = "macos")]
            cx.spawn(async move |_, cx| {
                // The open pages of the profile close at the next frame.
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                cx.update(|_| {
                    if let Some(mtm) = objc2::MainThreadMarker::new() {
                        crate::browser_view::data_store::forget(&id, mtm, |error| {
                            if let Some(error) = error {
                                log::debug!("A profile's store stayed on disk: {error}");
                            }
                        });
                    }
                });
            })
            .detach();
        });
    }
}

/// Fewer in the store than were sent to it is said.
#[cfg(target_os = "macos")]
fn imported_note(stored: usize, sent: usize, skipped: usize) -> String {
    let of = if stored < sent {
        format!(" of {sent}")
    } else {
        String::new()
    };
    format!("Imported {stored}{of} cookies, skipped {skipped}.")
}

#[cfg(test)]
mod tests {
    use super::super::SettingsTab;
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, base::Root, px, size};
    use perihelion_engine::Engine;

    #[cfg(target_os = "macos")]
    #[test]
    fn an_import_that_lost_cookies_says_so() {
        assert_eq!(imported_note(3, 3, 1), "Imported 3 cookies, skipped 1.");
        assert_eq!(
            imported_note(2, 3, 0),
            "Imported 2 of 3 cookies, skipped 0."
        );
    }

    #[gpui_kit::test]
    fn a_blank_profile_is_added_renamed_and_made_the_default(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(900.)), |window, app| {
            let view = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Browser, window, cx)
            });
            window.render_frame(app);
            // Opening the list would look through this machine's browsers: set it instead.
            view.update(app, |view, cx| {
                view.browser_profiles.adding = true;
                view.browser_profiles.sources = Some(Vec::new());
                cx.notify();
            });
            window.render_frame(app);
            window.click("browser-profile-blank", app);
        })
        .unwrap();
        cx.run_until_parked();
        let id = engine.settings().unwrap().browser_profiles[0].id.clone();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.rename_profile(id.clone(), "New profile".into(), window, cx);
                let (_, input, _) = view.browser_profiles.renaming.as_ref().unwrap();
                let input = input.clone();
                input.update(cx, |input, cx| input.set_value("Work", window, cx));
            });
            window.render_frame(app);
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(engine.settings().unwrap().browser_profiles[0].name, "Work");
    }
}

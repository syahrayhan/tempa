//! Which profile the pane's page uses, and choosing another.

use gpui_kit::component::{ActiveTheme as _, Sizable as _, button::ButtonVariants as _, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, assets::IconName, div, px,
};
use perihelion_engine::{AppSettings, BrowserProfile, DEFAULT_PROFILE};

use super::BrowserView;
use crate::motion::Button;

#[derive(Default)]
pub(super) struct Profiles {
    /// Every profile, as the settings list them.
    list: Vec<BrowserProfile>,
    /// The page's one; empty until the settings are applied.
    current: String,
    /// The one picked in the toolbar, over the default.
    chosen: Option<String>,
    picking: bool,
}

impl Profiles {
    pub(super) fn current(&self) -> &str {
        match self.current.as_str() {
            "" => DEFAULT_PROFILE,
            current => current,
        }
    }

    fn name(&self) -> &str {
        self.list
            .iter()
            .find(|profile| profile.id == self.current())
            .map_or("Default", |profile| profile.name.as_str())
    }
}

impl BrowserView {
    #[cfg(test)]
    pub(crate) fn profile(&self) -> &str {
        self.profiles.current()
    }

    /// A page keeps the profile it opened in; a removed one is left at once. Without a page,
    /// the default applies unless one was picked here.
    pub(super) fn follow_profiles(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        let list = settings.browser_profile_list();
        if self.profiles.list != list {
            self.profiles.list = list;
            cx.notify();
        }
        let exists = |id: &str| self.profiles.list.iter().any(|profile| profile.id == id);
        if self
            .profiles
            .chosen
            .as_deref()
            .is_some_and(|id| !exists(id))
        {
            self.profiles.chosen = None;
        }
        let current = self.profiles.current().to_owned();
        let wanted = match &self.profiles.chosen {
            Some(chosen) => chosen.clone(),
            None if self.has_page() && exists(&current) => current.clone(),
            None => settings.browser_default_profile_id().to_owned(),
        };
        if wanted != current {
            self.use_profile(wanted, cx);
        } else {
            self.profiles.current = current;
        }
    }

    fn has_page(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.page.is_some();
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// A web view's store is fixed when it is made, so the next render makes a new one.
    fn use_profile(&mut self, id: String, cx: &mut Context<Self>) {
        self.reset_element_pick(cx);
        self.pause_visual_review();
        #[cfg(target_os = "macos")]
        self.stop_recording(cx);
        self.profiles.current = id;
        #[cfg(target_os = "macos")]
        {
            self.page = None;
            self.panel_guard = None;
            self.requested = None;
            self.find = None;
        }
        self.page_error = None;
        self.loading = false;
        self.errors.clear();
        cx.notify();
    }

    fn choose_profile(&mut self, id: String, cx: &mut Context<Self>) {
        self.profiles.picking = false;
        self.profiles.chosen = Some(id.clone());
        if id != self.profiles.current() {
            self.use_profile(id, cx);
        }
        cx.notify();
    }

    /// Named once it is not Default, as T3 Code badges a tab outside the default profile.
    pub(super) fn profile_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let name = self.profiles.name().to_owned();
        let button = Button::new("browser-profile")
            .ghost()
            .xsmall()
            .icon(IconName::User)
            .accessibility_label(SharedString::from(format!("Browser profile: {name}")))
            .toggled(self.profiles.picking)
            .on_click(cx.listener(|this, _, _, cx| {
                this.profiles.picking = !this.profiles.picking;
                cx.notify();
            }));
        match self.profiles.current() {
            DEFAULT_PROFILE => button,
            _ => button.label(name),
        }
        .into_any_element()
    }

    /// The list sits in the pane, not in a menu: the native page draws over menus.
    pub(super) fn render_profile_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.profiles.picking {
            return None;
        }
        let current = self.profiles.current().to_owned();
        Some(
            v_flex()
                .id("browser-profile-list")
                .max_h(px(220.))
                .overflow_y_scroll()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Open browser in a profile"),
                )
                .children(self.profiles.list.iter().map(|profile| {
                    let id = profile.id.clone();
                    Button::new(SharedString::from(format!("browser-profile-{id}")))
                        .ghost()
                        .xsmall()
                        .w_full()
                        .flex_none()
                        .toggled(id == current)
                        .label(profile.name.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_profile(id.clone(), cx);
                        }))
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, size};

    #[gpui_kit::test]
    fn the_pane_follows_the_default_profile_and_leaves_a_removed_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(700.), px(500.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let mut settings = AppSettings::default();
        let work = settings.add_browser_profile("Work").unwrap();
        let play = settings.add_browser_profile("Play").unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), DEFAULT_PROFILE);
            settings.browser_default_profile = work.clone();
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), work);

            window.render_frame(app);
            window.click("browser-profile", app);
            window.render_frame(app);
            window.click(SharedString::from(format!("browser-profile-{play}")), app);
            assert_eq!(view.read(app).profiles.current(), play);
            // A pick stays over the default until its profile is removed.
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), play);
            settings.remove_browser_profile(&play);
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), work);
        })
        .unwrap();
    }
}

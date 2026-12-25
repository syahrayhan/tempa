//! The About page's rows on newer releases of Perihelion.
use super::{Look, SettingsTab, SettingsView, setting_row};
use crate::motion::Button;
use crate::updates::update_track;
use gpui_kit::component::{Disableable as _, Sizable as _, button::ButtonVariants as _, h_flex};
use gpui_kit::{AnyElement, Context, ParentElement as _, Styled as _, Window};
use perihelion_engine::UpdateTrack;

impl SettingsView {
    /// The menu's "Check for Updates…": the page that has the check, and a check.
    pub(crate) fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(SettingsTab::About, window, cx);
        if self.settings.check_app_updates {
            self.updates
                .update(cx, |updates, cx| updates.check_app(true, cx));
        }
    }

    pub(super) fn app_update_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let on = self.settings.check_app_updates;
        let app = &self.updates.read(cx).app;
        let (checking, answered, failed) = (app.checking(), app.answered(), app.failed);
        let release = app.release.clone().filter(|_| on);
        let status = match &release {
            Some(release) => format!(
                "Perihelion {} is available. Download it from the release page; Perihelion does not \
                 install it itself.",
                release.version
            ),
            None if !on => "Update checks are off.".to_owned(),
            None if checking => "Checking for updates…".to_owned(),
            None if failed => "Could not check for updates.".to_owned(),
            None if answered => "You are up to date.".to_owned(),
            None => "Current version of the application.".to_owned(),
        };
        let check = Button::new("check-app-update")
            .small()
            .outline()
            .label("Check for updates")
            .disabled(!on || checking)
            .on_click(cx.listener(|this, _, _, cx| {
                this.updates
                    .update(cx, |updates, cx| updates.check_app(true, cx))
            }));
        let actions = h_flex()
            .gap_2()
            .children(release.map(|release| {
                Button::new("download-app-update")
                    .small()
                    .primary()
                    .label("Download")
                    .on_click(move |_, _, cx| cx.open_url(&release.url))
            }))
            .child(check);
        let automatic = self.toggle(
            "check-app-updates",
            "Check for Perihelion updates",
            on,
            |s, on| s.check_app_updates = on,
            cx,
        );
        let track = self.segmented(
            "update-track",
            "Update track",
            &[
                ("Stable", UpdateTrack::Stable),
                ("Nightly", UpdateTrack::Nightly),
            ],
            update_track(self.settings.update_track),
            |this, track, _, cx| {
                this.set(cx, |s| s.update_track = Some(track));
                this.updates.update(cx, |updates, cx| updates.reset_app(cx))
            },
            cx,
        );
        vec![
            setting_row(look, "Version", Some(status.into()), actions),
            setting_row(
                look,
                "Check for Perihelion updates",
                Some("Ask GitHub for a newer release, at start and then every hour.".into()),
                automatic,
            ),
            setting_row(
                look,
                "Update track",
                Some("Nightly lists only releases published as nightly builds.".into()),
                track,
            ),
            self.command_line_row(look, cx),
        ]
    }
}

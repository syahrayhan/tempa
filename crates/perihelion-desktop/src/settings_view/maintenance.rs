//! The Maintenance page: updates, background activity, keeping awake,
//! storage and diagnostics. Names and wording follow T3 Code's.

use super::{Group, Look, Sections, SettingsView, setting_row};
use crate::motion::Button;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::{AnyElement, Context, IntoElement as _, SharedString};
use perihelion_engine::{AppSettings, Background, PowerProfile};

/// A pause row: id, title, whether it is on and how to set it.
type Pause = (&'static str, &'static str, bool, fn(&mut AppSettings, bool));

const PROFILES: [(&str, PowerProfile); 3] = [
    ("Balanced", PowerProfile::Balanced),
    ("Performance", PowerProfile::Performance),
    ("Battery saver", PowerProfile::BatterySaver),
];

fn profile_note(profile: PowerProfile) -> &'static str {
    match profile {
        PowerProfile::Balanced => {
            "Pauses background checks while Perihelion is in the background, the computer is locked or it is in low power mode."
        }
        PowerProfile::Performance => "Allows background checks while Perihelion is open.",
        PowerProfile::BatterySaver => {
            "Also pauses background checks when the computer is on battery."
        }
    }
}

impl SettingsView {
    pub(super) fn maintenance_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let updates = vec![
            self.switch_row(
                &look,
                "provider-update-checks",
                "Provider update checks",
                "Check installed agent CLIs for newer versions. Nothing is installed unless you click Update or turn on automatic updates.",
                s.check_provider_releases,
                |s, v| s.check_provider_releases = v,
                cx,
            ),
            self.switch_row(
                &look,
                "continue-interrupted-turns",
                "Continue threads after restarts",
                "At launch, carry on turns that stopped because Perihelion closed. After three restarts in a row without finishing, or with a permission question open, a thread waits for you.",
                s.continue_interrupted_turns,
                |s, v| s.continue_interrupted_turns = v,
                cx,
            ),
        ];
        let mut background = self.background_rows(&look, cx);
        background.push(self.switch_row(
            &look,
            "keep-awake",
            "Keep awake while agents work",
            "Stop the computer from going to sleep while agents are working, and let it sleep once they finish. Closing a laptop lid still puts it to sleep.",
            s.keep_awake,
            |s, v| s.keep_awake = v,
            cx,
        ));
        vec![
            self.section(&look, Group::Updates, updates),
            self.section(&look, Group::Activity, background),
            (Group::Storage, self.storage_section(&look, cx)),
            self.section(&look, Group::Processes, {
                let mut rows = self.process_rows(&look, cx);
                rows.append(&mut self.resource_rows(&look, cx));
                rows
            }),
            (Group::Diagnostics, self.render_diagnostics(&look, cx)),
        ]
    }

    /// The profile, and under "Advanced" the choices it makes one by one.
    fn background_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let s = &self.settings;
        let custom = s.has_custom_background();
        let advanced = custom || self.show_background_advanced;
        let choices: Vec<_> = PROFILES
            .iter()
            .map(|&(label, profile)| (label, Some(profile)))
            .chain([("Advanced", None)])
            .collect();
        let profile = self.segmented(
            "power",
            "Background activity",
            &choices,
            (!advanced).then_some(s.power_profile),
            |this, choice, _, cx| {
                this.show_background_advanced = choice.is_none();
                match choice {
                    Some(profile) => this.set(cx, |s| s.set_power_profile(profile)),
                    None => cx.notify(),
                }
            },
            cx,
        );
        let note: SharedString = if custom {
            let label = s.power_profile.label();
            format!("Uses custom intervals. Shared policy: {label}.").into()
        } else {
            profile_note(s.power_profile).into()
        };
        let mut rows = vec![setting_row(
            look,
            "Background activity",
            Some(note),
            profile,
        )];
        if !advanced {
            return rows;
        }

        let resolved = Background::of(s);
        let policy = self.segmented(
            "shared-policy",
            "Shared policy",
            &PROFILES,
            s.power_profile,
            |this, profile, _, cx| this.set(cx, |s| s.power_profile = profile),
            cx,
        );
        rows.push(setting_row(
            look,
            "Shared policy",
            Some("Controls when background work may run.".into()),
            policy,
        ));
        let fetch = self.segmented(
            "fetch",
            "Git fetch interval",
            &[
                ("Off", 0u32),
                ("30 seconds", 30),
                ("1 minute", 60),
                ("5 minutes", 300),
            ],
            resolved.git_fetch_secs,
            |this, secs, _, cx| this.set(cx, |s| s.auto_fetch_secs = Some(secs)),
            cx,
        );
        rows.push(setting_row(
            look,
            "Git fetch interval",
            Some("Refresh remote branch status in the background.".into()),
            fetch,
        ));
        let health = self.segmented(
            "provider-health",
            "Provider health interval",
            &[
                ("Off", 0u32),
                ("1 minute", 60),
                ("5 minutes", 300),
                ("15 minutes", 900),
            ],
            resolved.provider_health_secs,
            |this, secs, _, cx| this.set(cx, |s| s.provider_health_secs = Some(secs)),
            cx,
        );
        rows.push(setting_row(
            look,
            "Provider health interval",
            Some("Look again for installed agent CLIs.".into()),
            health,
        ));
        let switches: [Pause; 3] = [
            (
                "pause-locked",
                "Pause when host is locked",
                resolved.pause_when_locked,
                |s, v| s.pause_when_locked = Some(v),
            ),
            (
                "pause-low-power",
                "Pause on host low power",
                resolved.pause_when_low_power,
                |s, v| s.pause_when_low_power = Some(v),
            ),
            (
                "pause-battery",
                "Pause on battery",
                resolved.pause_when_on_battery,
                |s, v| s.pause_when_on_battery = Some(v),
            ),
        ];
        for (id, title, on, apply) in switches {
            rows.push(self.switch_row(look, id, title, "", on, apply, cx));
        }
        rows.push(setting_row(
            look,
            "Reset background activity",
            Some("Back to the balanced profile.".into()),
            Button::new("reset-background")
                .disabled(
                    self.locked_by(&[
                        "power_profile",
                        "auto_fetch_secs",
                        "provider_health_secs",
                        "pause_when_locked",
                        "pause_when_low_power",
                        "pause_when_on_battery",
                    ])
                    .is_some(),
                )
                .outline()
                .small()
                .label("Reset all")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_background_advanced = false;
                    this.set(cx, |s| s.set_power_profile(PowerProfile::Balanced));
                }))
                .into_any_element(),
        ));
        rows
    }
}

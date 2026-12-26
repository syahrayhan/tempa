//! The Devices tab: "Use devices", agent access, the tool versions, what this
//! computer has for iOS and Android, and Android over Wi-Fi.

use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, input::Input, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Task, Window, div, px,
};
use perihelion_engine::{Devices, HostReport, ToolVersions};

use super::{Group, Sections, SettingsView, new_input, read_text, setting_row};
use crate::motion::Button;
use gpui_kit::component::input::InputState;

pub(super) struct DevicePage {
    /// What was found, once looked at.
    found: Option<(HostReport, ToolVersions)>,
    pair_address: Entity<InputState>,
    pair_code: Entity<InputState>,
    connect_address: Entity<InputState>,
    /// What `adb` said last: text and whether it is an error.
    answer: Option<(SharedString, bool)>,
    checking: Task<()>,
    busy: bool,
    pub(super) testing: super::device_sources::Testing,
}

impl DevicePage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            found: None,
            pair_address: new_input(window, cx, "Address and pairing port", ""),
            pair_code: new_input(window, cx, "Six digit code", ""),
            connect_address: new_input(window, cx, "Address and port", ""),
            answer: None,
            checking: Task::ready(()),
            busy: false,
            testing: Default::default(),
        }
    }
}

impl SettingsView {
    /// Looks for the tools and versions again. Starts and downloads nothing.
    pub(super) fn check_devices(&mut self, cx: &mut Context<Self>) {
        let devices = self.engine.devices();
        let look = cx.background_spawn(async move { (devices.report(), devices.versions()) });
        self.devices.found = None;
        self.devices.checking = cx.spawn(async move |this, cx| {
            let found = look.await;
            let _ = this.update(cx, |this, cx| {
                this.devices.found = Some(found);
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Runs `adb pair` or `adb connect` in the background and shows its answer.
    fn adb_over_wifi(
        &mut self,
        work: impl FnOnce(&Devices) -> Result<String, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.devices.busy {
            return;
        }
        self.devices.busy = true;
        self.devices.answer = None;
        let devices = self.engine.devices();
        let work = cx.background_spawn(async move { work(&devices) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.devices.busy = false;
                this.devices.answer = Some(match result {
                    Ok(answer) => (answer.into(), false),
                    Err(error) => (error.into(), true),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_devices_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let found = self.devices.found.as_ref();
        let hub = found.map_or(perihelion_engine::DEVICE_HUB_VERSION, |(_, v)| v.required);
        let use_devices = self.toggle(
            "use-devices",
            "Use devices",
            s.use_devices,
            |s, on| {
                // The download is accepted in the Device panel's setup, not here.
                s.use_devices = on;
                s.agent_device_access &= on;
            },
            cx,
        );
        let agents = self.toggle(
            "agent-device-access",
            "Agents can use devices",
            s.agent_device_access,
            |s, on| s.agent_device_access = on && s.use_devices,
            cx,
        );
        let versions: SharedString = match found {
            None => "Checking…".into(),
            Some((_, versions)) => {
                let installed = if versions.installed.is_empty() {
                    "Not installed".to_owned()
                } else {
                    versions.installed.join(", ")
                };
                format!(
                    "Running: {} · Required: {} · Installed: {installed}. Tools update \
                     automatically on this host when needed.",
                    versions.running.as_deref().unwrap_or("Not running"),
                    versions.required,
                )
                .into()
            }
        };
        let check = Button::new("device-versions")
            .small()
            .label("Check versions")
            .disabled(found.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.check_devices(cx)));
        let mut rows = vec![
            setting_row(
                &look,
                "Use devices",
                Some(
                    format!(
                        "Open simulators and emulators in the Device panel. The first use there \
                         asks, then downloads the device hub {hub} from npm."
                    )
                    .into(),
                ),
                use_devices,
            ),
            setting_row(
                &look,
                "Agents can use devices",
                Some(
                    format!(
                        "Let agents open and drive simulators, emulators and connected Android phones. The first use \
                         downloads agent-device {} from npm. Restart existing agent sessions \
                         after turning this on.",
                        perihelion_engine::AGENT_DEVICE_VERSION
                    )
                    .into(),
                ),
                agents,
            ),
            setting_row(&look, "Device hub", Some(versions), check),
        ];
        if let Some((report, _)) = found {
            let path = |path: &Option<std::path::PathBuf>| {
                path.as_ref()
                    .map_or("Not found".to_owned(), |path| path.display().to_string())
            };
            let ios = match &report.ios_problem {
                Some(problem) => problem.clone(),
                None => format!("Xcode tools: {}", path(&report.xcrun)),
            };
            let mut android = vec![
                format!("adb: {}", path(&report.sdk.adb)),
                format!("Emulator: {}", path(&report.sdk.emulator)),
                format!("ffmpeg: {}", path(&report.ffmpeg)),
            ];
            android.extend(report.android_problem.clone());
            android.extend(report.emulator_problem.clone());
            rows.push(setting_row(&look, "iOS", Some(ios.into()), div()));
            rows.push(setting_row(
                &look,
                "Android",
                Some(android.join("\n").into()),
                div(),
            ));
        }
        let field = |input: &Entity<InputState>, width: f32| {
            div().w(px(width)).child(Input::new(input).small())
        };
        let pair = h_flex()
            .gap_2()
            .flex_wrap()
            .child(field(&self.devices.pair_address, 200.))
            .child(field(&self.devices.pair_code, 110.))
            .child(
                Button::new("device-pair")
                    .small()
                    .label("Pair")
                    .disabled(self.devices.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let address = read_text(&this.devices.pair_address, cx);
                        let code = read_text(&this.devices.pair_code, cx);
                        // The code is used once and kept nowhere.
                        this.devices
                            .pair_code
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        this.adb_over_wifi(move |devices| devices.pair(&address, &code), cx);
                    })),
            );
        let connect = h_flex()
            .gap_2()
            .child(field(&self.devices.connect_address, 200.))
            .child(
                Button::new("device-connect")
                    .small()
                    .label("Connect")
                    .disabled(self.devices.busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let address = read_text(&this.devices.connect_address, cx);
                        this.adb_over_wifi(move |devices| devices.connect(&address), cx);
                    })),
            );
        let mut wifi = vec![
            setting_row(
                &look,
                "Pair",
                Some("From Developer options → Wireless debugging → Pair with code.".into()),
                pair,
            ),
            setting_row(
                &look,
                "Connect",
                Some("The address shown under Wireless debugging.".into()),
                connect,
            ),
        ];
        if let Some((answer, error)) = &self.devices.answer {
            let color = if *error {
                crate::theme::palette(cx).removed
            } else {
                look.muted
            };
            wifi.push(
                v_flex()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(color)
                    .child(answer.clone())
                    .into_any_element(),
            );
        }
        vec![
            self.section(&look, Group::Devices, rows),
            self.render_device_sources(&look, cx),
            self.section(&look, Group::Wifi, wifi),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SettingsTab, SettingsView};
    use gpui_kit::{
        AppContext as _, TestAppContext, base::Root, px, size, test::TestWindowExt as _,
    };
    use perihelion_engine::Engine;

    #[gpui_kit::test]
    fn devices_tab_turns_devices_on_and_off_and_checks_the_code(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(900.), px(900.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Devices, window, cx)
            });
            window.render_frame(app);
            window.click("use-devices", app);
            window.render_frame(app);
            let on = engine.settings().unwrap();
            assert!(on.use_devices && !on.devices_set_up && !on.agent_device_access);
            window.click("agent-device-access", app);
            window.render_frame(app);
            assert!(engine.settings().unwrap().agent_device_access);
            window.click("use-devices", app);
            window.render_frame(app);
            let off = engine.settings().unwrap();
            assert!(!off.use_devices && !off.agent_device_access);
            // A bad code never reaches adb.
            view.update(app, |view, cx| {
                view.devices.pair_address.update(cx, |state, cx| {
                    state.set_value("10.0.0.2:37000", window, cx)
                });
            });
            window.render_frame(app);
            window.click("device-pair", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|app| {
            let (answer, error) = view.read(app).devices.answer.clone().unwrap();
            assert!(error);
            assert_eq!(answer.as_ref(), "Enter the six digit pairing code.");
        });
    }
}

//! Settings → SnapShots, and the setup that asks macOS for what a capture
//! needs. Only its "Allow" buttons ever ask.

use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, button::ButtonVariants as _, h_flex,
    switch::Switch, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, AsyncApp, Context, Entity, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, WeakEntity, Window, div, px,
};
use perihelion_engine::SnapSound;

use super::managed_note;
use super::snapshot_recorder::{Recorded, ShortcutRecorder};
use super::{Group, Look, Sections, SettingsView, setting_row};
use crate::motion::Button;
use crate::snapshot::{self, Permission};

/// What the page holds.
pub(super) struct SnapShotsPanel {
    recorder: Entity<ShortcutRecorder>,
    _saved: Subscription,
}

impl SnapShotsPanel {
    pub(super) fn new(
        engine: perihelion_engine::Engine,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let recorder = cx.new(|cx| ShortcutRecorder::new(engine, window, cx));
        let saved = cx.subscribe(&recorder, |this, _, event: &Recorded, cx| {
            let shortcut = event.0.clone();
            this.set(cx, |s| s.snap_shot.shortcut = shortcut);
            // A workspace applies this too; the page alone must as well.
            snapshot::sync(&this.settings.snap_shot, cx);
        });
        Self {
            recorder,
            _saved: saved,
        }
    }
}

/// Whether every permission the settings need is given.
fn access_ready(include_app_text: bool, cx: &App) -> bool {
    let system = snapshot::system(cx);
    system.allowed(Permission::ScreenRecording)
        && (!include_app_text || system.allowed(Permission::Accessibility))
}

impl SettingsView {
    fn set_snapshots(&mut self, on: bool, cx: &mut Context<Self>) {
        self.set(cx, |s| s.snap_shot.enabled = on);
        snapshot::sync(&self.settings.snap_shot, cx);
    }

    fn open_snapshot_setup(
        &mut self,
        was_enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (engine, view) = (self.engine.clone(), cx.weak_entity());
        let setup = cx.new(|cx| Setup {
            recorder: {
                let recorder = cx.new(|cx| ShortcutRecorder::new(engine.clone(), window, cx));
                cx.subscribe(&recorder, |this: &mut Setup, _, event: &Recorded, cx| {
                    let shortcut = event.0.clone();
                    this.view(cx, |view, cx| {
                        view.set(cx, |s| s.snap_shot.shortcut = shortcut);
                        snapshot::sync(&view.settings.snap_shot, cx);
                    });
                })
                .detach();
                recorder
            },
            view,
            was_enabled,
            shortcut_step: false,
            tested: None,
        });
        crate::dialogs::form(window, cx, move |form, _, _| {
            let closed = setup.clone();
            form.title("Set up snapshots")
                .on_close(move |_, _, cx| closed.update(cx, |setup, cx| setup.leave(cx)))
                .child(setup.clone())
        });
    }

    pub(super) fn snapshots_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let system = snapshot::system(cx);
        let supported = system.supported();
        let settings = &self.settings.snap_shot;
        let enabled = settings.enabled && supported;
        let (listening, problem) = snapshot::state(cx);
        let complete = listening && access_ready(settings.include_app_text, cx);
        let status: SharedString = if !supported {
            "Not available on this system yet.".into()
        } else if !enabled {
            "Turn this on to set up snapshots.".into()
        } else if let Some(problem) = problem {
            format!("Capture needs attention. {problem}").into()
        } else if complete {
            "Ready to capture".into()
        } else if listening {
            "Shortcut saved".into()
        } else {
            "Finish shortcut setup".into()
        };
        let locked = self.locked_by(&["snap_shot.enabled"]);
        let switch = Switch::new("snapshots-enabled")
            .accessibility_label("Enable snapshots")
            .checked(enabled)
            .disabled(!supported || locked.is_some())
            .on_click(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.set_snapshots(on, cx);
                if on && !access_ready(this.settings.snap_shot.include_app_text, cx) {
                    this.open_snapshot_setup(false, window, cx);
                }
            }));
        let setup_label = if access_ready(settings.include_app_text, cx) {
            "Manage capture"
        } else {
            "Continue setup"
        };
        let control = h_flex()
            .gap_2()
            .when(enabled && !complete, |row| {
                row.child(
                    Button::new("snapshots-setup")
                        .outline()
                        .xsmall()
                        .label(setup_label)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_snapshot_setup(true, window, cx)
                        })),
                )
            })
            .child(switch);
        let note = format!("Capture a window and attach it to your current draft. {status}");
        let mut rows = vec![setting_row(&look, "SnapShots", Some(note.into()), control)];
        if enabled {
            rows.extend(self.snapshot_rows(&look, cx));
        }
        vec![self.section(&look, Group::SnapShots, rows)]
    }

    fn snapshot_rows(&self, look: &Look, cx: &mut Context<Self>) -> [AnyElement; 5] {
        let settings = &self.settings.snap_shot;
        let sound = settings.play_sound.then_some(settings.sound);
        let menu = self.segmented(
            "snapshot-sound",
            "Snapshot sound",
            &[
                ("Off", None),
                ("Whoosh (Default)", Some(SnapSound::SoftPop)),
                ("Click", Some(SnapSound::CameraShutter)),
            ],
            sound,
            |this, sound, _, cx| {
                this.set(cx, |s| {
                    s.snap_shot.play_sound = sound.is_some();
                    s.snap_shot.sound = sound.unwrap_or(s.snap_shot.sound);
                });
                snapshot::sync(&this.settings.snap_shot, cx);
            },
            cx,
        );
        let chosen = settings.sound;
        let play = Button::new("snapshot-sound-play")
            .ghost()
            .small()
            .icon(IconName::Play)
            .accessibility_label("Play snapshot sound")
            .disabled(sound.is_none())
            .on_click(move |_, _, cx| snapshot::play(chosen, cx));
        [
            self.switch_row(
                look,
                "snapshots-app-text",
                "Include app text",
                "Include text and controls when the app makes them available.",
                settings.include_app_text,
                |s, on| s.snap_shot.include_app_text = on,
                cx,
            ),
            setting_row(
                look,
                "Capture shortcut",
                Some("Capture the window you're using without switching apps.".into()),
                managed_note(
                    self.locked_by(&["snap_shot.shortcut"]),
                    self.snapshots.recorder.clone(),
                ),
            ),
            setting_row(
                look,
                "Capture sound",
                Some("Choose the sound played when capture starts.".into()),
                h_flex().gap_2().child(menu).child(play),
            ),
            self.switch_row(
                look,
                "snapshots-flash",
                "Capture flash",
                "Show a gentle cue on the captured window.",
                settings.flash,
                |s, on| s.snap_shot.flash = on,
                cx,
            ),
            self.switch_row(
                look,
                "snapshots-animations",
                "Capture animations",
                "Animate captured windows into your draft.",
                settings.animations,
                |s, on| s.snap_shot.animations = on,
                cx,
            ),
        ]
    }
}

/// The dialog's two steps: access, then the shortcut.
struct Setup {
    view: WeakEntity<SettingsView>,
    recorder: Entity<ShortcutRecorder>,
    was_enabled: bool,
    shortcut_step: bool,
    tested: Option<SharedString>,
}

impl Setup {
    fn view(&self, cx: &mut App, act: impl FnOnce(&mut SettingsView, &mut Context<SettingsView>)) {
        let _ = self.view.update(cx, |view, cx| act(view, cx));
    }

    /// Closed before capture works: it stays off unless it was on before.
    fn leave(&mut self, cx: &mut Context<Self>) {
        let ready = snapshot::system(cx).allowed(Permission::ScreenRecording);
        if !ready && !self.was_enabled {
            self.view(cx, |view, cx| view.set_snapshots(false, cx));
        }
        self.view(cx, |_, cx| cx.notify());
    }

    /// Takes a picture as the shortcut would, and throws it away.
    fn test(&mut self, cx: &mut Context<Self>) {
        let system = snapshot::system(cx);
        self.tested = Some("Testing…".into());
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let taken = cx
                .background_spawn(async move { snapshot::take(&*system) })
                .await;
            let said = match taken {
                Ok(taken) => {
                    snapshot::discard(&taken.path);
                    "Snapshot test worked.".into()
                }
                Err(error) => error.to_string().into(),
            };
            let _ = this.update(cx, |this, cx| {
                this.tested = Some(said);
                cx.notify();
            });
        })
        .detach();
    }

    fn permission_row(
        &self,
        permission: Permission,
        title: &'static str,
        note: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let allowed = snapshot::system(cx).allowed(permission);
        let muted = cx.theme().muted_foreground;
        let id = match permission {
            Permission::ScreenRecording => "snapshot-allow-screen",
            Permission::Accessibility => "snapshot-allow-accessibility",
        };
        h_flex()
            .gap_4()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .gap_1()
                    .child(div().text_sm().font_medium().child(title))
                    .child(div().text_xs().text_color(muted).child(note)),
            )
            .child(if allowed {
                div().text_sm().child("Allowed").into_any_element()
            } else {
                Button::new(id)
                    .outline()
                    .small()
                    .label("Allow")
                    .accessibility_label(format!("Allow {title}"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        snapshot::system(cx).ask(permission);
                        cx.open_url(permission.settings_url());
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let system = snapshot::system(cx);
        let screen = system.allowed(Permission::ScreenRecording);
        let (listening, _) = snapshot::state(cx);
        let close = Button::new("snapshot-setup-close")
            .outline()
            .small()
            .label(if listening { "Close" } else { "Finish later" })
            .on_click(cx.listener(|this, _, window, cx| {
                this.leave(cx);
                gpui_kit::component::WindowExt::close_dialog(window, cx);
            }));
        let heading = |title: &'static str, note: &'static str| {
            v_flex()
                .gap_1()
                .child(div().font_medium().child(title))
                .child(div().text_sm().text_color(muted).child(note))
        };
        let body = v_flex().gap_4().min_w(px(0.));
        if self.shortcut_step {
            return body
                .child(heading(
                    "Choose your shortcut",
                    "Use both Shift keys, or record a different shortcut.",
                ))
                .child(self.recorder.clone())
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("snapshot-setup-back")
                                .ghost()
                                .small()
                                .label("Back")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.shortcut_step = false;
                                    cx.notify();
                                })),
                        )
                        .child(close),
                );
        }
        body.child(heading(
            "Allow snapshots",
            if screen {
                "Test a snapshot of the current window. If macOS asks to bypass its window \
                 picker, choose Allow. The test image is discarded."
            } else {
                "Allow each permission, then continue."
            },
        ))
        .child(self.permission_row(
            Permission::ScreenRecording,
            "Screen Recording",
            "Capture the window you're using.",
            cx,
        ))
        .child(self.permission_row(
            Permission::Accessibility,
            "Accessibility",
            "Optional. Include text and controls from the captured app.",
            cx,
        ))
        .children(
            self.tested
                .clone()
                .map(|said| div().text_sm().text_color(muted).child(said)),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .when(screen, |row| {
                    row.child(
                        Button::new("snapshot-setup-test")
                            .ghost()
                            .small()
                            .label("Test snapshot")
                            .on_click(cx.listener(|this, _, _, cx| this.test(cx))),
                    )
                })
                .child(close)
                .child(
                    Button::new("snapshot-setup-continue")
                        .primary()
                        .small()
                        .label("Continue")
                        .disabled(!screen)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shortcut_step = true;
                            // The permission may be new.
                            snapshot::restart(cx);
                            cx.notify();
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_view::{ROWS, SettingsTab};
    use crate::snapshot::fake::{Fake, window};
    use gpui_kit::base::Root;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext, size};
    use perihelion_engine::snapshots::Modifier;
    use perihelion_engine::{AppSettings, Engine, SnapShortcut};
    use std::sync::Arc;

    struct Page {
        engine: Engine,
        view: Entity<SettingsView>,
        window: AnyWindowHandle,
        fake: Arc<Fake>,
        _data: tempfile::TempDir,
    }

    /// The SnapShots page over a screen that is not this computer's.
    fn open(cx: &mut TestAppContext, settings: AppSettings, screen_recording: bool) -> Page {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine.save_settings(&settings).unwrap();
        let fake = Fake::new(Vec::new(), (1, 1));
        fake.lock().screen_recording = screen_recording;
        cx.update(|app| {
            gpui_kit::init(app);
            snapshot::install(fake.clone(), app);
        });
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(900.)), |window, app| {
            let page = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(page.clone());
            Root::new(page, window, app)
        });
        let page = Page {
            engine,
            view: view.unwrap(),
            window: window.into(),
            fake,
            _data: data,
        };
        let view = page.view.clone();
        frame(&page, cx, |window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::SnapShots, window, cx)
            });
        });
        page
    }

    fn frame(page: &Page, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(page.window, |_, window, app| {
            window.render_frame(app);
            act(window, app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn enabled() -> AppSettings {
        let mut settings = AppSettings::default();
        settings.snap_shot.enabled = true;
        settings
    }

    #[gpui_kit::test]
    fn switching_on_opens_the_setup_and_only_allow_asks_macos(cx: &mut TestAppContext) {
        let page = open(cx, AppSettings::default(), false);
        frame(&page, cx, |w, app| w.click("snapshots-enabled", app));
        frame(&page, cx, |w, app| assert!(w.has_active_dialog(app)));
        assert!(page.engine.settings().unwrap().snap_shot.enabled);
        assert!(page.fake.lock().asked.is_empty());
        assert!(page.fake.lock().registered.is_empty());

        frame(&page, cx, |w, app| w.click("snapshot-allow-screen", app));
        assert_eq!(page.fake.lock().asked, vec![Permission::ScreenRecording]);

        // Left before capture works: it goes off again.
        frame(&page, cx, |w, app| w.click("snapshot-setup-close", app));
        assert!(!page.engine.settings().unwrap().snap_shot.enabled);
    }

    #[gpui_kit::test]
    fn a_taken_chord_is_told_and_a_free_one_is_saved(cx: &mut TestAppContext) {
        let page = open(cx, enabled(), true);
        let status = |cx: &mut TestAppContext| {
            cx.update(|app| {
                let recorder = page.view.read(app).snapshots.recorder.clone();
                recorder.read(app).status.clone().unwrap_or_default()
            })
        };
        frame(&page, cx, |w, app| w.click("snapshot-shortcut", app));
        frame(&page, cx, |w, app| w.press("cmd-n", app));
        assert_eq!(status(cx), "This shortcut is New in most apps.");
        page.fake.lock().taken = true;
        frame(&page, cx, |w, app| w.press("ctrl-shift-2", app));
        assert_eq!(
            status(cx),
            "This shortcut is already used by the system or another app."
        );
        page.fake.lock().taken = false;
        frame(&page, cx, |w, app| w.press("ctrl-shift-2", app));
        assert_eq!(status(cx), "Ready to save.");
        frame(&page, cx, |w, app| w.click("snapshot-shortcut-save", app));
        assert_eq!(
            page.engine.settings().unwrap().snap_shot.shortcut,
            SnapShortcut::Chord("ctrl-shift-2".into())
        );
        // The saved one is the one registered now.
        assert_eq!(page.fake.lock().registered.len(), 2);
    }

    #[gpui_kit::test]
    fn both_keys_of_a_modifier_are_recorded_only_while_recording(cx: &mut TestAppContext) {
        let page = open(cx, enabled(), true);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(page.fake.lock().looks, 0);

        frame(&page, cx, |w, app| w.click("snapshot-shortcut", app));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.run_until_parked();
        let (left, right) = Modifier::Alt.masks();
        page.fake.lock().flags = left | right;
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.run_until_parked();
        let found = cx.update(|app| {
            let recorder = page.view.read(app).snapshots.recorder.clone();
            recorder.read(app).candidate.clone()
        });
        assert_eq!(found, Some(SnapShortcut::Pair(Modifier::Alt)));
    }

    #[gpui_kit::test]
    fn recording_the_saved_pair_takes_no_picture(cx: &mut TestAppContext) {
        let page = open(cx, enabled(), true);
        page.fake.lock().windows = vec![window(7, "main.rs", 40., 30.)];
        // The pair's watch runs on a thread of its own, on the real clock.
        cx.executor().allow_parking();
        let watched = |cx: &mut TestAppContext| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            cx.run_until_parked();
        };
        let poll = std::time::Duration::from_millis(60);
        cx.update(|app| snapshot::sync(&enabled().snap_shot, app));
        frame(&page, cx, |w, app| w.click("snapshot-shortcut", app));
        cx.executor().advance_clock(poll);
        cx.run_until_parked();
        let (left, right) = Modifier::Shift.masks();
        page.fake.lock().flags = left | right;
        cx.executor().advance_clock(poll);
        watched(cx);
        assert!(page.fake.lock().captured.is_empty(), "held while recorded");

        page.fake.lock().flags = 0;
        watched(cx);
        page.fake.lock().flags = left | right;
        watched(cx);
        assert_eq!(page.fake.lock().captured, vec![7]);
    }

    #[gpui_kit::test]
    fn the_search_knows_every_row_and_restore_leaves_capture_as_it_is(cx: &mut TestAppContext) {
        let mut settings = enabled();
        settings.snap_shot.flash = false;
        let page = open(cx, settings, true);
        ROWS.take();
        frame(&page, cx, |_, _| {});
        let rows = ROWS.take();
        assert!(rows.contains(&"Capture animations"));
        for row in rows {
            let found = Group::search(row);
            assert!(
                found
                    .iter()
                    .any(|f| f.group.tab() == SettingsTab::SnapShots),
                "the search does not find {row}"
            );
        }
        let mut settings = page.engine.settings().unwrap();
        assert_eq!(Group::restore_all(&mut settings), vec!["Capture flash"]);
        assert!(settings.snap_shot.enabled && settings.snap_shot.flash);
    }
}

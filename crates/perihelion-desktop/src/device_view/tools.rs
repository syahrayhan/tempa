//! The Tools drawer of an open device, with T3 Code's groups and words. Every
//! value shown was read from the device: a change is followed by a new read,
//! so a control that failed shows what the device still has.
//!
//! The screen is a native web view that draws over GPUI's popups, so choices
//! open inside the drawer instead of in a menu.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::component::{
    ElementExt as _,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::{Entity, Subscription};
use perihelion_engine::{
    DeviceAction, DeviceColorFilter, DeviceDetail, DeviceEventLine, DeviceOrientation,
    DevicePermission, DeviceSettings, DeviceTextSize, DeviceToggle, PermissionDecision,
};

use super::*;

/// From this width the drawer stands beside the screen, below it under this.
const SIDE_BY_SIDE: f32 = 700.;
const DRAWER_WIDTH: f32 = 288.;
const POLL: Duration = Duration::from_secs(2);

/// Cities offered for the location, as T3 Code does.
const PLACES: [(&str, f64, f64); 5] = [
    ("San Francisco", 37.7749, -122.4194),
    ("New York", 40.7128, -74.006),
    ("London", 51.5074, -0.1278),
    ("Stockholm", 59.3293, 18.0686),
    ("Tokyo", 35.6762, 139.6503),
];

/// What picking an entry of an open list does.
#[derive(Clone)]
enum Pick {
    Act(DeviceAction),
    Permission(DevicePermission),
}

pub(super) struct Drawer {
    pub(super) detail: Option<DeviceDetail>,
    /// The app in front. The App ID placeholder says the same: both change in
    /// [`DeviceView::set_foreground`] only.
    pub(super) foreground: Option<String>,
    /// Follows the simulator's app while the drawer shows.
    pub(super) watch: Option<Watch>,
    /// Why no element frames came.
    pub(super) frames_note: Option<SharedString>,
    pub(super) error: Option<SharedString>,
    pub(super) pending: bool,
    /// The list of choices that is open.
    choosing: Option<&'static str>,
    permission: DevicePermission,
    events_open: bool,
    pub(super) events: Vec<DeviceEventLine>,
    pub(super) url: Entity<InputState>,
    pub(super) app: Entity<InputState>,
    push: Entity<InputState>,
    pub(super) latitude: Entity<InputState>,
    pub(super) longitude: Entity<InputState>,
    pub(super) grant_app: Entity<InputState>,
    _entered: Vec<Subscription>,
    /// Set when the drawer goes: a command under way is ended.
    pub(super) cancel: Arc<AtomicBool>,
    work: Task<()>,
    _poll: Task<()>,
}

/// The `appstate` stream of one drawer, ended when dropped.
pub(super) struct Watch {
    stop: Arc<AtomicBool>,
    _heard: Task<()>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Drawer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

fn text_size_label(size: DeviceTextSize) -> &'static str {
    match size {
        DeviceTextSize::Small => "Small",
        DeviceTextSize::Default => "Default",
        DeviceTextSize::Large => "Large",
        DeviceTextSize::ExtraLarge => "Extra large",
    }
}

fn filter_label(filter: DeviceColorFilter) -> &'static str {
    match filter {
        DeviceColorFilter::None => "None",
        DeviceColorFilter::Grayscale => "Grayscale",
        DeviceColorFilter::RedGreen => "Red / green (protanopia)",
        DeviceColorFilter::GreenRed => "Green / red (deuteranopia)",
        DeviceColorFilter::BlueYellow => "Blue / yellow (tritanopia)",
    }
}

fn orientation_label(orientation: DeviceOrientation) -> &'static str {
    match orientation {
        DeviceOrientation::Portrait => "Portrait",
        DeviceOrientation::LandscapeLeft => "Landscape left",
        DeviceOrientation::UpsideDown => "Upside down",
        DeviceOrientation::LandscapeRight => "Landscape right",
    }
}

fn permission_label(permission: DevicePermission, ios: bool) -> &'static str {
    match permission {
        DevicePermission::Camera => "Camera",
        DevicePermission::Microphone => "Microphone",
        DevicePermission::Photos => "Photos",
        DevicePermission::Contacts => "Contacts",
        DevicePermission::Calendar => "Calendar",
        DevicePermission::Reminders => "Reminders",
        DevicePermission::Location => "Location",
        DevicePermission::Notifications => "Notifications",
        DevicePermission::Motion if ios => "Motion",
        DevicePermission::Motion => "Physical activity",
        DevicePermission::MediaLibrary => "Media library",
        DevicePermission::FaceId => "Face ID",
    }
}

impl DeviceView {
    pub(super) fn toggle_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drawer.take().is_some() || self.device.is_none() {
            cx.notify();
            return;
        }
        let android = self.is_android();
        let mut entered = Vec::new();
        let mut input =
            |placeholder: &str, send: Option<fn(&mut Self, &mut Window, &mut Context<Self>)>| {
                let state =
                    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.to_owned()));
                entered.push(cx.subscribe_in(
                    &state,
                    window,
                    move |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                        InputEvent::PressEnter { .. } => {
                            if let Some(send) = send {
                                send(this, window, cx);
                            }
                        }
                        // The buttons follow what the field holds.
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    },
                ));
                state
            };
        let url = input("https://… or myapp://", Some(Self::open_url));
        let app = input(
            if android {
                "Package name to launch"
            } else {
                "Bundle ID to launch"
            },
            Some(Self::launch),
        );
        let push = input("Alert text", Some(Self::send_push));
        let latitude = input("Latitude", None);
        let longitude = input("Longitude", None);
        let grant_app = input("App ID", None);
        // The simulator's events; its app in front comes over the stream.
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let Ok(wanted) = this.update(cx, |this, _| {
                    let open = this.drawer.as_ref()?.events_open && this.shown;
                    let device = this.device.clone().filter(|_| open)?;
                    Some((this.devices.clone(), device))
                }) else {
                    break;
                };
                let Some((devices, device)) = wanted else {
                    continue;
                };
                let read = cx.background_spawn(async move { devices.event_log(&device) });
                if let Ok(log) = read.await
                    && this
                        .update(cx, |this, cx| {
                            if let Some(drawer) = &mut this.drawer {
                                drawer.events = log;
                                cx.notify();
                            }
                        })
                        .is_err()
                {
                    break;
                }
            }
        });
        self.drawer = Some(Drawer {
            detail: None,
            foreground: None,
            watch: None,
            frames_note: None,
            error: None,
            pending: false,
            choosing: None,
            permission: DevicePermission::Camera,
            events_open: false,
            events: Vec::new(),
            url,
            app,
            push,
            latitude,
            longitude,
            grant_app,
            _entered: entered,
            cancel: Arc::default(),
            work: Task::ready(()),
            _poll: poll,
        });
        self.tools_request(None, None, window, cx);
    }

    /// Opens the simulator's `appstate` stream, once for an open drawer that
    /// shows. It runs on its own thread and the controls do not wait for it.
    pub(super) fn follow_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(device), Some(drawer)) = (&self.device, &mut self.drawer) else {
            return;
        };
        if !self.shown || drawer.watch.is_some() || device.platform != Platform::Ios {
            return;
        }
        let (devices, device) = (self.devices.clone(), device.clone());
        let stop: Arc<AtomicBool> = Arc::default();
        let stopped = stop.clone();
        let (say, heard) = async_channel::unbounded();
        std::thread::spawn(move || {
            devices.watch_foreground(&device, &stopped, |app| {
                let _ = say.try_send(app);
            });
        });
        let _heard = cx.spawn_in(window, async move |this, cx| {
            while let Ok(app) = heard.recv().await {
                let told =
                    this.update_in(cx, |this, window, cx| this.set_foreground(app, window, cx));
                if told.is_err() {
                    break;
                }
            }
        });
        drawer.watch = Some(Watch { stop, _heard });
    }

    fn set_foreground(&mut self, app: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drawer) = &mut self.drawer else {
            return;
        };
        let placeholder = app.clone().unwrap_or_else(|| "App ID".into());
        drawer.grant_app.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
        drawer.foreground = app;
        cx.notify();
    }

    fn is_android(&self) -> bool {
        self.device
            .as_ref()
            .is_some_and(|device| device.platform == Platform::Android)
    }

    /// Changes the device, if `action` says how, and reads it again. One at a
    /// time. `sent` is emptied when the change worked.
    pub(super) fn tools_request(
        &mut self,
        action: Option<DeviceAction>,
        sent: Option<Entity<InputState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(device), Some(drawer)) = (self.device.clone(), &mut self.drawer) else {
            return;
        };
        if drawer.pending {
            return;
        }
        drawer.pending = true;
        drawer.error = None;
        drawer.choosing = None;
        let (devices, cancel) = (self.devices.clone(), drawer.cancel.clone());
        let work = cx.background_spawn(async move {
            let failed = action.and_then(|action| devices.act(&device, &action, &cancel).err());
            (devices.detail(&device, &cancel), failed)
        });
        let android = self.is_android();
        let Some(drawer) = &mut self.drawer else {
            return;
        };
        drawer.work = cx.spawn_in(window, async move |this, cx| {
            let (detail, failed) = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(drawer) = &mut this.drawer else {
                    return;
                };
                drawer.pending = false;
                match failed {
                    Some(error) => {
                        drawer.error = Some(format!("Device action failed: {error}").into());
                    }
                    None => {
                        if let Some(sent) = sent {
                            sent.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                    }
                }
                let app = detail.foreground.clone();
                drawer.detail = Some(detail);
                if android {
                    this.set_foreground(app, window, cx);
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn typed(input: &Entity<InputState>, cx: &Context<Self>) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// Sends what `field` holds as the action `make` builds from it.
    fn submit(
        &mut self,
        field: fn(&Drawer) -> &Entity<InputState>,
        make: impl FnOnce(&Drawer, String) -> Option<DeviceAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drawer) = &self.drawer else {
            return;
        };
        if drawer.detail.is_none() || drawer.pending {
            return;
        }
        let input = field(drawer).clone();
        let text = Self::typed(&input, cx);
        if text.is_empty() {
            return;
        }
        if let Some(action) = make(drawer, text) {
            self.tools_request(Some(action), Some(input), window, cx);
        }
    }

    fn open_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(
            |d| &d.url,
            |_, url| Some(DeviceAction::OpenUrl(url)),
            window,
            cx,
        );
    }

    fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(
            |d| &d.app,
            |_, app| Some(DeviceAction::Launch(app)),
            window,
            cx,
        );
    }

    fn send_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(
            |d| &d.push,
            |drawer, text| {
                let app = drawer.foreground.clone()?;
                Some(DeviceAction::SendPush { app, text })
            },
            window,
            cx,
        );
    }

    /// The two fields, when they hold a place on Earth.
    fn place(drawer: &Drawer, cx: &Context<Self>) -> Option<(f64, f64)> {
        let number = |input, limit: f64| {
            let value = Self::typed(input, cx).parse::<f64>().ok()?;
            (value.abs() <= limit).then_some(value)
        };
        Some((
            number(&drawer.latitude, 90.)?,
            number(&drawer.longitude, 180.)?,
        ))
    }

    /// The app a permission is for: the one typed, or else the one the field
    /// offers.
    fn grant_target(drawer: &Drawer, cx: &Context<Self>) -> Option<String> {
        Some(Self::typed(&drawer.grant_app, cx))
            .filter(|app| !app.is_empty())
            .or_else(|| drawer.foreground.clone())
    }

    fn set_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((latitude, longitude)) = self
            .drawer
            .as_ref()
            .and_then(|drawer| Self::place(drawer, cx))
        else {
            return;
        };
        let action = DeviceAction::SetLocation {
            latitude,
            longitude,
        };
        self.tools_request(Some(action), None, window, cx);
    }

    fn decide(
        &mut self,
        decision: PermissionDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drawer) = &self.drawer else {
            return;
        };
        let Some(app) = Self::grant_target(drawer, cx) else {
            return;
        };
        let action = DeviceAction::Permission {
            app,
            permission: drawer.permission,
            decision,
        };
        self.tools_request(Some(action), None, window, cx);
    }

    /// The screen, with the drawer beside or under it.
    pub(super) fn with_tools(&self, screen: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        if self.drawer.is_none() {
            return screen;
        }
        let wide = self.wide;
        let this = cx.entity().downgrade();
        let drawer = div()
            .flex()
            .flex_col()
            .min_h_0()
            .border_color(cx.theme().border)
            .map(|d| match wide {
                true => d.w(px(DRAWER_WIDTH)).flex_none().border_l_1(),
                false => d.h(gpui_kit::relative(0.55)).flex_none().border_t_1(),
            })
            .child(self.render_drawer(cx));
        div()
            .flex()
            .map(|d| match wide {
                true => d.flex_row(),
                false => d.flex_col(),
            })
            .flex_1()
            .min_h_0()
            .on_prepaint(move |bounds, _, cx| {
                let wide = bounds.size.width >= px(SIDE_BY_SIDE);
                let this = this.clone();
                cx.defer(move |cx| {
                    let _ = this.update(cx, |this, cx| {
                        if this.wide != wide {
                            this.wide = wide;
                            cx.notify();
                        }
                    });
                });
            })
            .child(screen)
            .child(drawer)
            .into_any_element()
    }

    fn render_drawer(&self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(device), Some(drawer)) = (&self.device, &self.drawer) else {
            return div().into_any_element();
        };
        let palette = theme::palette(cx);
        let border = cx.theme().border;
        let ios = device.platform == Platform::Ios;
        let settings = drawer
            .detail
            .as_ref()
            .map(|detail| detail.settings)
            .unwrap_or_default();
        let foreground = drawer.foreground.clone();
        // Nothing can be changed before the first read, or during a change.
        let off = drawer.pending || drawer.detail.is_none();
        let empty = |input| Self::typed(input, cx).is_empty();
        let no_url = off || empty(&drawer.url);
        let no_app = off || empty(&drawer.app);
        let no_push = off || foreground.is_none() || empty(&drawer.push);
        let no_target = off || Self::grant_target(drawer, cx).is_none();
        let no_place = off || Self::place(drawer, cx).is_none();
        let note = |text: SharedString| {
            div()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(text)
        };
        let header = h_flex()
            .flex_none()
            .h_9()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(border)
            .child(div().text_sm().font_medium().child("Tools"))
            .when(drawer.pending, |row| row.child(Spinner::new().small()))
            .child(div().flex_1())
            .child(
                Button::new("device-tools-close")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .accessibility_label("Close tools")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_tools(window, cx))),
            );

        let section = |title: &'static str| {
            v_flex()
                .flex_none()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(palette.text_secondary)
                        .child(title),
                )
        };

        let app = section("App")
            .child(row(
                "Foreground",
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .truncate()
                    .child(foreground.clone().unwrap_or_else(|| "-".into())),
                cx,
            ))
            .when_some(foreground.clone(), |section, app| {
                let (quit, relaunch) = (app.clone(), app);
                section.child(
                    h_flex()
                        .gap_1p5()
                        .child(act_button("device-terminate", "Terminate", off).on_click(
                            cx.listener(move |this, _, window, cx| {
                                let action = DeviceAction::Terminate(quit.clone());
                                this.tools_request(Some(action), None, window, cx);
                            }),
                        ))
                        .child(act_button("device-relaunch", "Relaunch", off).on_click(
                            cx.listener(move |this, _, window, cx| {
                                let action = DeviceAction::Launch(relaunch.clone());
                                this.tools_request(Some(action), None, window, cx);
                            }),
                        )),
                )
            })
            .child(submit_row(
                &drawer.url,
                "URL to open",
                off,
                act_button("device-open-url", "Open", no_url)
                    .on_click(cx.listener(|this, _, window, cx| this.open_url(window, cx))),
            ))
            .child(submit_row(
                &drawer.app,
                "App to launch",
                off,
                act_button("device-launch", "Launch", no_app)
                    .on_click(cx.listener(|this, _, window, cx| this.launch(window, cx))),
            ));

        let mut system = section(if ios { "Simulator" } else { "Emulator" })
            .child(row(
                "Appearance",
                h_flex().gap_1().children([false, true].map(|dark| {
                    let (id, label) = if dark {
                        ("device-dark", "Dark")
                    } else {
                        ("device-light", "Light")
                    };
                    act_button(id, label, off)
                        .selected(settings.dark == Some(dark))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let action = DeviceAction::Appearance { dark };
                            this.tools_request(Some(action), None, window, cx);
                        }))
                })),
                cx,
            ))
            .child(self.choice(
                "device-text-size",
                "Text size",
                settings.text_size.map(text_size_label).unwrap_or("Unknown"),
                DeviceTextSize::ALL.map(|size| {
                    let pick = Pick::Act(DeviceAction::TextSize(size));
                    (text_size_label(size), pick)
                }),
                off,
                cx,
            ));
        if ios {
            system = system
                .child(row(
                    "Liquid Glass",
                    h_flex().gap_1().children([false, true].map(|tinted| {
                        let (id, label) = if tinted {
                            ("device-tinted", "Tinted")
                        } else {
                            ("device-clear-glass", "Clear")
                        };
                        act_button(id, label, off || settings.tinted_glass.is_none())
                            .selected(settings.tinted_glass == Some(tinted))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let action = DeviceAction::LiquidGlass { tinted };
                                this.tools_request(Some(action), None, window, cx);
                            }))
                    })),
                    cx,
                ))
                .child(self.choice(
                    "device-color-filter",
                    "Color filter",
                    settings.color_filter.map(filter_label).unwrap_or("Unknown"),
                    DeviceColorFilter::ALL.map(|filter| {
                        let pick = Pick::Act(DeviceAction::ColorFilter(filter));
                        (filter_label(filter), pick)
                    }),
                    off,
                    cx,
                ));
        } else {
            system = system.child(self.choice(
                "device-orientation",
                "Orientation",
                "Rotate to…",
                DeviceOrientation::ALL.map(|to| {
                    let pick = Pick::Act(DeviceAction::Orientation(to));
                    (orientation_label(to), pick)
                }),
                off,
                cx,
            ));
        }
        for (label, id, toggle, value) in switches(ios, &settings) {
            system = system.child(row(
                label,
                Switch::new(id)
                    .accessibility_label(label)
                    .checked(value.unwrap_or(false))
                    .disabled(off || value.is_none())
                    .on_click(cx.listener(move |this, on: &bool, window, cx| {
                        let action = DeviceAction::Toggle(toggle, *on);
                        this.tools_request(Some(action), None, window, cx);
                    })),
                cx,
            ));
        }

        let accessibility = section("Accessibility")
            .child(row(
                "Overlay element frames",
                Switch::new("device-frames")
                    .accessibility_label("Overlay element frames")
                    .checked(self.frames_on)
                    .disabled(self.devices.access().is_none())
                    .on_click(cx.listener(|this, on: &bool, _, cx| this.set_frames(*on, cx))),
                cx,
            ))
            .when_some(
                drawer.frames_note.clone().filter(|_| self.frames_on),
                |section, why| section.child(note(why)),
            );

        let location = section("Location")
            .child(
                h_flex().gap_1p5().children(
                    [
                        (&drawer.latitude, "Latitude"),
                        (&drawer.longitude, "Longitude"),
                    ]
                    .map(|(input, name)| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(input).small().aria_label(name).disabled(off))
                    }),
                ),
            )
            .child(self.choice(
                "device-place",
                "Preset",
                "Preset…",
                PLACES.map(|(name, latitude, longitude)| {
                    let action = DeviceAction::SetLocation {
                        latitude,
                        longitude,
                    };
                    (name, Pick::Act(action))
                }),
                off,
                cx,
            ))
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        act_button("device-set-location", "Set", no_place).on_click(
                            cx.listener(|this, _, window, cx| this.set_location(window, cx)),
                        ),
                    )
                    .when(ios, |buttons| {
                        buttons.child(act_button("device-clear-location", "Clear", off).on_click(
                            cx.listener(|this, _, window, cx| {
                                if let Some(drawer) = &this.drawer {
                                    for input in [&drawer.latitude, &drawer.longitude] {
                                        input.update(cx, |input, cx| {
                                            input.set_value("", window, cx)
                                        });
                                    }
                                }
                                let action = DeviceAction::ClearLocation;
                                this.tools_request(Some(action), None, window, cx);
                            }),
                        ))
                    }),
            );

        let mut decisions = vec![
            ("device-grant", "Grant", PermissionDecision::Grant),
            ("device-revoke", "Revoke", PermissionDecision::Revoke),
        ];
        if ios {
            decisions.push(("device-reset", "Reset", PermissionDecision::Reset));
        }
        let permissions = section("Permissions")
            .child(
                Input::new(&drawer.grant_app)
                    .small()
                    .aria_label("App ID")
                    .disabled(off),
            )
            .child(
                self.choice(
                    "device-permission",
                    "Permission",
                    permission_label(drawer.permission, ios),
                    DevicePermission::on(device.platform)
                        .map(|p| (permission_label(p, ios), Pick::Permission(p))),
                    off,
                    cx,
                ),
            )
            .child(h_flex().gap_1p5().children(decisions.into_iter().map(
                |(id, label, decision)| {
                    act_button(id, label, no_target).on_click(
                        cx.listener(move |this, _, window, cx| this.decide(decision, window, cx)),
                    )
                },
            )));

        let body = v_flex()
            .id("device-tools")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .when(drawer.detail.is_none(), |body| {
                body.child(
                    div()
                        .px_3()
                        .py_2()
                        .child(note("Reading device settings…".into())),
                )
            })
            .when_some(
                self.listing
                    .as_ref()
                    .map(|listing| listing.all_warnings().collect::<Vec<_>>())
                    .filter(|warnings| !warnings.is_empty()),
                |body, warnings| {
                    body.child(section("Host diagnostics").child(note(warnings.join("\n").into())))
                },
            )
            .child(app)
            .child(system)
            .child(accessibility)
            .child(location)
            .child(permissions)
            .when(ios, |body| {
                let none = foreground.is_none();
                body.child(
                    section("Push notification")
                        .child(submit_row(
                            &drawer.push,
                            "Alert text",
                            off || none,
                            act_button("device-push", "Send", no_push).on_click(
                                cx.listener(|this, _, window, cx| this.send_push(window, cx)),
                            ),
                        ))
                        .when(none, |section| {
                            section.child(note("Open an app first.".into()))
                        }),
                )
            })
            .when(ios, |body| {
                body.child(
                    v_flex()
                        .flex_none()
                        .px_3()
                        .py_2()
                        .gap_1()
                        .child(
                            Button::new("device-events")
                                .ghost()
                                .small()
                                .icon(if drawer.events_open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .label("Event log")
                                .selected(drawer.events_open)
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_events(cx))),
                        )
                        .when(drawer.events_open && drawer.events.is_empty(), |log| {
                            log.child(note("No events yet.".into()))
                        })
                        .when(drawer.events_open, |log| {
                            log.children(drawer.events.iter().rev().map(|event| {
                                h_flex()
                                    .gap_2()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(palette.text_secondary)
                                            .child(event.time.clone()),
                                    )
                                    .child(div().min_w_0().truncate().child(event.summary.clone()))
                            }))
                        }),
                )
            });

        v_flex()
            .flex_1()
            .min_h_0()
            .child(header)
            // Above the scroll, so a failure shows from any section.
            .when_some(drawer.error.clone(), |drawer, error| {
                drawer.child(
                    div().flex_none().px_3().py_2().child(
                        LiveRegion::new("device-tools-error", error)
                            .text_xs()
                            .text_color(cx.theme().danger),
                    ),
                )
            })
            .child(body)
            .into_any_element()
    }

    /// A value that opens its choices below it.
    fn choice(
        &self,
        id: &'static str,
        label: &'static str,
        shown: &'static str,
        options: impl IntoIterator<Item = (&'static str, Pick)>,
        off: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.drawer.as_ref().is_some_and(|d| d.choosing == Some(id));
        let value = Button::new(id)
            .small()
            .label(shown)
            .accessibility_label(format!("{label}: {shown}"))
            .disabled(off)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(drawer) = &mut this.drawer {
                    drawer.choosing = (drawer.choosing != Some(id)).then_some(id);
                    cx.notify();
                }
            }));
        v_flex()
            .gap_1()
            .child(row(label, value, cx))
            .when(open && !off, |list| {
                list.children(options.into_iter().enumerate().map(|(ix, (name, pick))| {
                    Button::new((id, ix))
                        .ghost()
                        .small()
                        .label(name)
                        .selected(shown == name)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick(pick.clone(), window, cx)
                        }))
                }))
            })
            .into_any_element()
    }

    fn pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drawer) = &mut self.drawer else {
            return;
        };
        drawer.choosing = None;
        match pick {
            Pick::Permission(permission) => drawer.permission = permission,
            Pick::Act(action) => {
                // A preset also fills the two fields.
                if let DeviceAction::SetLocation {
                    latitude,
                    longitude,
                } = action
                {
                    for (input, value) in
                        [(&drawer.latitude, latitude), (&drawer.longitude, longitude)]
                    {
                        input.update(cx, |input, cx| {
                            input.set_value(value.to_string(), window, cx)
                        });
                    }
                }
                self.tools_request(Some(action), None, window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_events(&mut self, cx: &mut Context<Self>) {
        let (Some(device), Some(drawer)) = (self.device.clone(), &mut self.drawer) else {
            return;
        };
        drawer.events_open = !drawer.events_open;
        cx.notify();
        if !drawer.events_open {
            return;
        }
        let (devices, gone) = (self.devices.clone(), drawer.cancel.clone());
        let read = cx.background_spawn(async move { devices.event_log(&device) });
        cx.spawn(async move |this, cx| {
            let log = read.await;
            let _ = this.update(cx, |this, cx| {
                // Another device's drawer may be open by now.
                let Some(drawer) = &mut this.drawer else {
                    return;
                };
                if gone.load(Ordering::SeqCst) {
                    return;
                }
                match log {
                    Ok(log) => drawer.events = log,
                    Err(error) => drawer.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Draws the accessibility elements over the screen while on.
    pub(super) fn set_frames(&mut self, on: bool, cx: &mut Context<Self>) {
        self.frames_on = on;
        cx.notify();
        if !on {
            self.frames_poll = Task::ready(());
            self.script("window.perihelion?.frames([])", cx);
            return;
        }
        self.frames_poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(read) = this.update(cx, |this, _| {
                    let device = this.device.clone().filter(|_| this.shown)?;
                    Some((this.devices.clone(), device))
                }) else {
                    break;
                };
                if let Some((devices, device)) = read {
                    let frames = cx
                        .background_spawn(async move { devices.frames(&device) })
                        .await;
                    let told = this.update(cx, |this, cx| {
                        let why = match frames {
                            // A failed read keeps the last frames on screen.
                            Err(error) => Some(error.into()),
                            Ok(frames) => {
                                if let Ok(json) = serde_json::to_string(&frames) {
                                    this.script(&format!("window.perihelion?.frames({json})"), cx);
                                }
                                frames.is_empty().then(|| "No elements found.".into())
                            }
                        };
                        if let Some(drawer) = &mut this.drawer
                            && drawer.frames_note != why
                        {
                            drawer.frames_note = why;
                            cx.notify();
                        }
                    });
                    if told.is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(POLL).await;
            }
        });
    }
}

/// The switches of a platform, with what was read for each.
fn switches(
    ios: bool,
    settings: &DeviceSettings,
) -> Vec<(&'static str, &'static str, DeviceToggle, Option<bool>)> {
    let motion = (
        "Reduce Motion",
        "device-reduce-motion",
        DeviceToggle::ReduceMotion,
        settings.reduce_motion,
    );
    if !ios {
        return vec![
            motion,
            (
                "Network",
                "device-network",
                DeviceToggle::Network,
                settings.network,
            ),
        ];
    }
    vec![
        motion,
        (
            "Increase Contrast",
            "device-contrast",
            DeviceToggle::IncreaseContrast,
            settings.increase_contrast,
        ),
        (
            "Reduce Transparency",
            "device-transparency",
            DeviceToggle::ReduceTransparency,
            settings.reduce_transparency,
        ),
        (
            "Show Borders",
            "device-borders",
            DeviceToggle::ShowBorders,
            settings.show_borders,
        ),
        (
            "VoiceOver",
            "device-voiceover",
            DeviceToggle::VoiceOver,
            settings.voice_over,
        ),
    ]
}

/// A label with its control on the right.
fn row(label: &'static str, control: impl IntoElement, cx: &App) -> AnyElement {
    h_flex()
        .justify_between()
        .gap_3()
        .min_h(px(28.))
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(theme::palette(cx).text_secondary)
                .child(label),
        )
        .child(h_flex().min_w_0().justify_end().child(control))
        .into_any_element()
}

fn act_button(id: &'static str, label: &'static str, off: bool) -> Button {
    Button::new(id).small().label(label).disabled(off)
}

/// A field with the button that sends it.
fn submit_row(
    input: &Entity<InputState>,
    label: &'static str,
    off: bool,
    send: Button,
) -> AnyElement {
    h_flex()
        .gap_1p5()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).small().aria_label(label).disabled(off)),
        )
        .child(send)
        .into_any_element()
}

//! One Device tab: first-time setup, the device list, and a device's live screen.
//!
//! The engine runs the device hub. The screen is a small page in a web view
//! (`assets/device/viewer.html`) that only talks to the hub on loopback. Every
//! hub call and external command runs on a background thread.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use async_channel::Sender;
use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button as KitButton, ButtonVariants as _},
    h_flex,
    live_region::LiveRegion,
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, EventEmitter, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task, Window, div, img,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    AppSettings, DEVICE_HUB_VERSION, Device, Devices, Engine, HostReport, LOCAL_DEVICE_SOURCE,
    Listing, Platform, clear_screenshot_files,
};

use crate::motion::{Button, Surface};
use crate::theme;

mod fold;
mod tools;

/// The video page. It gets the hub's address and token from an init script.
#[cfg(target_os = "macos")]
const PAGE: &str = include_str!("../assets/device/viewer.html");
/// Tests and other platforms have no web view: they show the last still.
const WEB_VIEW: bool = cfg!(all(target_os = "macos", not(test)));

/// Events emitted by [`DeviceView`].
#[derive(Clone, Debug)]
pub enum DeviceEvent {
    Close,
    /// Attach this screenshot file to the agent composer.
    AttachScreenshot(PathBuf),
    /// Move the device into the box over the chat, and back.
    Float,
    Dock,
    /// This device is now open here.
    Opened(Device),
    SettingsChanged(Box<AppSettings>),
}

struct Shot {
    path: PathBuf,
    image: Arc<Image>,
}

/// What the video page says.
enum FromPage {
    Reconnect,
    /// The stream has a new size, as after folding.
    Resized,
}

pub struct DeviceView {
    engine: Engine,
    devices: Arc<Devices>,
    screenshot_dir: PathBuf,
    settings: AppSettings,
    /// The hub answered since "Use devices" was turned on.
    hub_ready: bool,
    report: Option<HostReport>,
    listing: Option<Listing>,
    /// The sources being listed, apart from what the user does here. True when
    /// asked again meanwhile.
    asking: HashMap<String, (Task<()>, bool)>,
    /// The device this tab shows.
    device: Option<Device>,
    /// Label of the running device action, if any.
    busy: Option<SharedString>,
    /// Last outcome: text and whether it is an error.
    status: Option<(SharedString, bool)>,
    action_motion: Surface<SharedString>,
    shot: Option<Shot>,
    /// The Android device was turned to landscape.
    landscape: bool,
    floating: bool,
    /// The web view draws over everything, so the owner says when it may.
    shown: bool,
    #[cfg(target_os = "macos")]
    page: Option<gpui_kit::Entity<gpui_webview::WebView>>,
    page_error: Option<SharedString>,
    /// The Tools drawer, while it is open.
    drawer: Option<tools::Drawer>,
    /// Wide enough for the drawer to stand beside the screen.
    wide: bool,
    /// Element frames are drawn over the screen.
    frames_on: bool,
    frames_poll: Task<()>,
    hinge: fold::Hinge,
    /// The page asked for a new connection.
    from_page: Sender<FromPage>,
    _listen: Task<()>,
    _task: Task<()>,
}

impl EventEmitter<DeviceEvent> for DeviceView {}

impl DeviceView {
    pub fn new(
        engine: Engine,
        screenshot_dir: PathBuf,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let devices = engine.devices();
        let mut this = Self::empty(engine, devices, screenshot_dir, cx);
        if this.set_up() {
            this.refresh(cx);
        }
        this
    }

    fn empty(
        engine: Engine,
        devices: Arc<Devices>,
        screenshot_dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let (from_page, asked) = async_channel::unbounded();
        let listen = cx.spawn(async move |this, cx| {
            while let Ok(asked) = asked.recv().await {
                let heard = this.update(cx, |this, cx| match asked {
                    FromPage::Reconnect => this.reconnect(cx),
                    FromPage::Resized => this.read_fold(cx),
                });
                if heard.is_err() {
                    break;
                }
            }
        });
        Self {
            settings: engine.settings().unwrap_or_default(),
            engine,
            devices,
            screenshot_dir,
            hub_ready: false,
            report: None,
            listing: None,
            asking: HashMap::new(),
            device: None,
            busy: None,
            status: None,
            action_motion: Surface::default(),
            shot: None,
            landscape: false,
            floating: false,
            shown: false,
            #[cfg(target_os = "macos")]
            page: None,
            page_error: None,
            drawer: None,
            wide: false,
            frames_on: false,
            frames_poll: Task::ready(()),
            hinge: fold::Hinge::default(),
            from_page,
            _listen: listen,
            _task: Task::ready(()),
        }
    }

    pub fn device_id(&self) -> Option<&str> {
        self.device.as_ref().map(|device| device.id.as_str())
    }

    pub fn device(&self) -> Option<&Device> {
        self.device.as_ref()
    }

    /// Shows a device that is open already, as one an agent opened.
    pub fn show(&mut self, device: Device, cx: &mut Context<Self>) {
        if self.device.as_ref() == Some(&device) {
            return;
        }
        self.forget_device();
        self.drop_page();
        self.shot = None;
        self.landscape = false;
        self.device = Some(device);
        self.read_fold(cx);
        cx.notify();
    }

    /// The tab's title: the device's name once one is open.
    pub fn title(&self) -> Option<SharedString> {
        Some(self.device.as_ref()?.name.clone().into())
    }

    /// Stands in for an opened device where a test has no hub.
    #[cfg(test)]
    pub(crate) fn show_for_test(&mut self, id: &str) {
        self.device = Some(Device {
            id: id.into(),
            name: id.into(),
            version: String::new(),
            platform: Platform::Ios,
            booted: true,
            physical: false,
            source: String::new(),
        });
    }

    #[cfg(test)]
    pub(crate) fn is_shown(&self) -> bool {
        self.shown
    }

    pub fn set_floating(&mut self, floating: bool, cx: &mut Context<Self>) {
        self.floating = floating;
        cx.notify();
    }

    /// Shows or hides the screen. A hidden screen stops streaming.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        // A hidden drawer holds no stream; the next render opens it again.
        if !shown && let Some(drawer) = &mut self.drawer {
            drawer.watch = None;
        }
        cx.notify();
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            page.update(cx, |page, _| {
                if let Err(error) = page.set_visible(shown) {
                    log::warn!("device screen visibility: {error}");
                }
            });
            self.script(
                if shown {
                    "window.perihelion?.start()"
                } else {
                    "window.perihelion?.stop()"
                },
                cx,
            );
        }
    }

    pub fn apply_settings(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        let was_set_up = self.set_up();
        self.settings = settings.clone();
        if !settings.use_devices {
            self.hub_ready = false;
            self.listing = None;
            self.asking.clear();
            self.device = None;
            self.busy = None;
            self._task = Task::ready(());
            self.forget_device();
            self.drop_page();
        } else if !was_set_up && self.set_up() {
            self.refresh(cx);
        }
        cx.notify();
    }

    fn set_up(&self) -> bool {
        self.settings.use_devices && self.settings.devices_set_up
    }

    /// Says whether the change was saved; a failure is shown.
    fn save(&mut self, change: impl FnOnce(&mut AppSettings), cx: &mut Context<Self>) -> bool {
        let saved = self.engine.settings().and_then(|mut settings| {
            change(&mut settings);
            self.engine.save_settings(&settings)?;
            // Read again: a managed policy may hold a value.
            self.engine.settings()
        });
        let ok = saved.is_ok();
        match saved {
            Ok(settings) => {
                self.settings = settings.clone();
                cx.emit(DeviceEvent::SettingsChanged(Box::new(settings)));
            }
            Err(error) => self.action_failed(error.to_string()),
        }
        cx.notify();
        ok
    }

    /// Runs `work` off the UI thread under a busy label, which `work` may
    /// change. One action at a time.
    fn run<T: Send + 'static>(
        &mut self,
        label: &'static str,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Devices, &dyn Fn(&str)) -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(label.into());
        self.status = None;
        cx.notify();
        let devices = self.devices.clone();
        let (progress, steps) = async_channel::unbounded::<String>();
        let work = cx.background_spawn(async move {
            work(&devices, &|step| {
                let _ = progress.try_send(step.to_owned());
            })
        });
        self._task = cx.spawn(async move |this, cx| {
            while let Ok(step) = steps.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.busy = Some(step.into());
                    cx.notify();
                });
            }
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(value) => done(this, value, cx),
                    Err(error) => this.action_failed(error),
                }
                cx.notify();
            });
        });
    }

    /// Starts the hub if needed and lists the devices. Each other source answers
    /// when it can.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let sources = self.devices.sources();
        let ids: Vec<String> = sources.iter().map(|source| source.id.clone()).collect();
        if !sources.is_empty() || self.listing.is_some() {
            self.listing.get_or_insert_default().expect(sources);
        }
        for id in ids {
            self.list_source(id, cx);
        }
        self.run(
            "Finding devices…",
            cx,
            |devices, progress| {
                let found = devices.list_local(progress)?;
                Ok((devices.report(), found))
            },
            |this, (report, found), _| {
                this.hub_ready = true;
                this.report = Some(report);
                this.listing
                    .get_or_insert_default()
                    .put(LOCAL_DEVICE_SOURCE, found);
            },
        );
    }

    /// Lists one source again, without making the panel busy.
    fn list_source(&mut self, id: String, cx: &mut Context<Self>) {
        let listing = self.listing.iter_mut().flat_map(|l| &mut l.sources);
        for source in listing.filter(|source| source.id == id) {
            source.loading = true;
            source.error = None;
        }
        cx.notify();
        // The answer under way may be from before what asks now.
        if let Some((_, again)) = self.asking.get_mut(&id) {
            *again = true;
            return;
        }
        let (send, answer) = async_channel::bounded(1);
        self.devices.list_in_background(id.clone(), move |found| {
            let _ = send.try_send(found);
        });
        let asked = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let found = answer.recv().await;
            let _ = this.update(cx, |this, cx| {
                let again = this.asking.remove(&asked).is_some_and(|(_, again)| again);
                if let Ok(found) = found {
                    this.listing.get_or_insert_default().put(&asked, found);
                }
                if again {
                    this.list_source(asked, cx);
                }
                cx.notify();
            });
        });
        self.asking.insert(id, (task, false));
    }

    /// Boots `device` if needed and shows its screen.
    pub fn open(&mut self, device: Device, cx: &mut Context<Self>) {
        let label = if device.booted {
            "Opening device…"
        } else {
            "Starting device…"
        };
        self.run(
            label,
            cx,
            move |devices, progress| {
                if device.source == LOCAL_DEVICE_SOURCE {
                    devices.start(progress)?;
                }
                progress(label);
                devices.open(&device)
            },
            |this, device, cx| {
                cx.emit(DeviceEvent::Opened(device.clone()));
                this.forget_device();
                this.drop_page();
                this.shot = None;
                this.landscape = false;
                this.device = Some(device);
                this.read_fold(cx);
            },
        );
    }

    /// Powers `device` off. The tab showing it closes.
    fn power_off(&mut self, device: Device, cx: &mut Context<Self>) {
        let source = device.source.clone();
        self.run(
            "Stopping device…",
            cx,
            move |devices, _| devices.shutdown(&device),
            |this, (), cx| {
                this.list_source(source, cx);
                if this.device.take().is_some() {
                    this.forget_device();
                    this.drop_page();
                    cx.emit(DeviceEvent::Close);
                }
            },
        );
    }

    fn stop_all(&mut self, cx: &mut Context<Self>) {
        let running: Vec<Device> = self
            .listing
            .iter()
            .flat_map(|listing| &listing.devices)
            .filter(|device| device.booted && !device.physical)
            .cloned()
            .collect();
        let sources: BTreeSet<String> = running.iter().map(|d| d.source.clone()).collect();
        self.run(
            "Stopping devices…",
            cx,
            move |devices, _| Ok(devices.shutdown_all(&running)),
            |this, stopped, cx| {
                if let Err(error) = stopped {
                    this.action_failed(error);
                }
                for source in sources {
                    this.list_source(source, cx);
                }
            },
        );
    }

    /// Deletes the `device-*.png` files in the screenshot folder.
    fn clear_screenshots(&mut self, cx: &mut Context<Self>) {
        let dir = self.screenshot_dir.clone();
        self.run(
            "Clearing screenshots",
            cx,
            move |_, _| clear_screenshot_files(&dir),
            |this, count, _| {
                if this.shot.as_ref().is_some_and(|shot| !shot.path.exists()) {
                    this.shot = None;
                }
                let noun = if count == 1 {
                    "screenshot"
                } else {
                    "screenshots"
                };
                this.status = Some((format!("Removed {count} {noun}").into(), false));
            },
        );
    }

    fn take_screenshot(&mut self, cx: &mut Context<Self>) {
        let Some(device) = self.device.clone() else {
            return;
        };
        let dir = self.screenshot_dir.clone();
        self.run(
            "Capturing screenshot",
            cx,
            move |devices, _| {
                let path = devices.screenshot(&device, &dir)?;
                let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
                Ok((path, bytes))
            },
            |this, (path, bytes), _| {
                this.status = Some(("Screenshot saved".into(), false));
                this.shot = Some(Shot {
                    path,
                    image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
                });
            },
        );
    }

    fn attach(&mut self, cx: &mut Context<Self>) {
        if let (None, Some(shot)) = (&self.busy, &self.shot) {
            cx.emit(DeviceEvent::AttachScreenshot(shot.path.clone()));
        }
    }

    fn rotate(&mut self, cx: &mut Context<Self>) {
        let Some(device) = &self.device else {
            return;
        };
        if device.platform == Platform::Ios {
            return self.script("window.perihelion?.rotate()", cx);
        }
        let (device, landscape) = (device.clone(), !self.landscape);
        self.run(
            "Rotating device…",
            cx,
            move |devices, _| devices.rotate_android(&device, landscape),
            move |this, (), _| this.landscape = landscape,
        );
    }

    /// Runs `script` in the screen's page.
    fn script(&self, script: &str, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page
            && let Err(error) = page.read(cx).raw().evaluate_script(script)
        {
            log::warn!("device screen: {error}");
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (script, cx);
    }

    /// Closes the drawer and ends what it and the hinge were waiting for.
    fn forget_device(&mut self) {
        self.drawer = None;
        self.frames_on = false;
        self.frames_poll = Task::ready(());
        self.hinge = fold::Hinge::default();
    }

    fn drop_page(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.page = None;
        }
        self.page_error = None;
    }

    /// Restarts the hub if it died and loads the page again.
    fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.drop_page();
        self.refresh(cx);
    }

    #[cfg(target_os = "macos")]
    fn ensure_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(device) = &self.device else {
            return;
        };
        if !WEB_VIEW || !self.shown || self.page.is_some() || self.page_error.is_some() {
            return;
        }
        // No access means the hub died; the body offers to reconnect.
        let Some(access) = self.devices.access_for(&device.source) else {
            return;
        };
        let url = match self.devices.page_url(PAGE) {
            Ok(url) => url,
            Err(error) => return self.page_error = Some(error.into()),
        };
        // shortcut: the page keeps the colors it opened with, until the next open.
        let css = |color: gpui_kit::Hsla| {
            let color = gpui_kit::Rgba::from(color);
            let byte = |part: f32| (part * 255.).round() as u8;
            format!("rgb({} {} {})", byte(color.r), byte(color.g), byte(color.b))
        };
        let config = serde_json::json!({
            "hub": access.origin(),
            "token": access.token,
            "platform": device.platform,
            "pooled": self.pooled(device),
            "device": device.id,
            "bg": css(cx.theme().background),
            "fg": css(cx.theme().foreground),
        });
        let from_page = self.from_page.clone();
        let only = url.clone();
        let builder = wry::WebViewBuilder::new()
            .with_url(url)
            .with_accept_first_mouse(true)
            .with_initialization_script(format!("window.perihelionDevice = {config};"))
            .with_ipc_handler(move |request| {
                let body = request.body();
                if body.contains("\"reconnect\"") {
                    let _ = from_page.try_send(FromPage::Reconnect);
                } else if body.contains("\"resized\"") {
                    let _ = from_page.try_send(FromPage::Resized);
                }
            })
            .with_navigation_handler(move |to| to == only)
            .with_permission_handler(|_| wry::PermissionResponse::Deny)
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny);
        match gpui_webview::WebView::build(builder, window, cx) {
            Ok(page) => self.page = Some(cx.new(|_| page)),
            Err(error) => {
                log::warn!("creating the device screen: {error}");
                self.page_error = Some(format!("The web view could not start: {error}").into());
            }
        }
    }

    /// Leased from a pool: it streams and takes input, and is given back. There
    /// is nothing to run commands on.
    fn pooled(&self, device: &Device) -> bool {
        let sources = self.listing.iter().flat_map(|listing| &listing.sources);
        sources
            .into_iter()
            .any(|source| source.id == device.source && source.pooled)
    }

    /// The hub of the shown device runs.
    fn connected(&self) -> bool {
        let source = self
            .device
            .as_ref()
            .map_or(LOCAL_DEVICE_SOURCE, |device| device.source.as_str());
        self.devices.access_for(source).is_some()
    }

    fn action_failed(&mut self, reason: String) {
        self.status = Some((format!("Device action failed: {reason}").into(), true));
    }

    fn render_action_status(&mut self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let (text, color) = match (&self.busy, &self.status) {
            (Some(label), _) => (Some(label.clone()), palette.text_secondary),
            (None, Some((text, error))) => (
                Some(text.clone()),
                if *error {
                    cx.theme().danger
                } else {
                    palette.added
                },
            ),
            (None, None) => (None, palette.text_secondary),
        };
        // Clearing the row is immediate. A redraw (including a device refresh)
        // should never restart the acknowledgement of an unchanged result.
        let visible = text.is_some();
        let opacity = self
            .action_motion
            .frame_if(text.clone(), visible, window, cx)
            .opacity();
        h_flex()
            .items_center()
            .gap_2()
            .px_3()
            .min_h(px(20.))
            .text_xs()
            .opacity(opacity)
            .when(self.busy.is_some(), |row| row.child(Spinner::new().small()))
            .child(
                LiveRegion::new("device-action-status", text.unwrap_or_default())
                    .min_w_0()
                    .truncate()
                    .text_color(color),
            )
            .into_any_element()
    }

    /// An icon button of the toolbar.
    fn tool(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        enabled: bool,
        on_click: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> KitButton {
        self.tool_button(id, icon, label)
            .disabled(!enabled)
            .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
    }

    fn tool_button(&self, id: &'static str, icon: IconName, label: &'static str) -> KitButton {
        KitButton::new(id)
            .ghost()
            .small()
            .icon(icon)
            .tooltip(label)
            .accessibility_label(label)
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let idle = self.busy.is_none();
        let live = idle && WEB_VIEW;
        let header = theme::layout::panel_header(cx).gap_1().child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_medium()
                .child(self.title().unwrap_or_else(|| "Devices".into())),
        );
        let close = self.tool(
            "device-close",
            IconName::Close,
            "Close device panel",
            true,
            |_, cx| cx.emit(DeviceEvent::Close),
            cx,
        );
        let Some(device) = &self.device else {
            return header
                .when(self.set_up(), |header| {
                    header
                        .child(self.tool(
                            "device-clear-shots",
                            IconName::Trash,
                            "Clear screenshots",
                            idle,
                            Self::clear_screenshots,
                            cx,
                        ))
                        .child(self.tool(
                            "device-refresh",
                            IconName::RefreshCw,
                            "Refresh devices",
                            idle,
                            Self::refresh,
                            cx,
                        ))
                        .child(self.tool(
                            "device-stop-all",
                            IconName::PowerOff,
                            "Stop all devices",
                            idle,
                            Self::stop_all,
                            cx,
                        ))
                })
                .child(close)
                .into_any_element();
        };
        let android = device.platform == Platform::Android;
        let pooled = self.pooled(device);
        let header = header
            .child(self.tool(
                "device-home",
                IconName::House,
                "Home",
                live,
                |this, cx| this.script("window.perihelion?.button('home')", cx),
                cx,
            ))
            .when(android, |header| {
                header
                    .child(self.tool(
                        "device-back",
                        IconName::ArrowLeft,
                        "Back",
                        live,
                        |this, cx| this.script("window.perihelion?.button('back')", cx),
                        cx,
                    ))
                    .child(self.tool(
                        "device-recents",
                        IconName::Square,
                        "Recents",
                        live,
                        |this, cx| this.script("window.perihelion?.button('recents')", cx),
                        cx,
                    ))
            })
            .when(!pooled, |header| {
                header.child(self.tool(
                    "device-rotate",
                    IconName::RotateCw,
                    "Rotate device",
                    idle && (WEB_VIEW || android),
                    Self::rotate,
                    cx,
                ))
            });
        let header = if pooled {
            header
        } else {
            self.fold_buttons(header, cx)
                .child(
                    self.tool_button("device-tools-toggle", IconName::Settings2, "Device tools")
                        .selected(self.drawer.is_some())
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_tools(window, cx))),
                )
                .child(self.tool(
                    "device-shot",
                    IconName::Camera,
                    "Save screenshot",
                    idle,
                    Self::take_screenshot,
                    cx,
                ))
                .child(self.tool(
                    "device-attach",
                    IconName::Paperclip,
                    "Attach screenshot to chat",
                    idle && self.shot.is_some(),
                    Self::attach,
                    cx,
                ))
        };
        let (power_id, power) = if pooled {
            ("device-return", "Return device to the pool")
        } else {
            ("device-power-off", "Power off device")
        };
        header
            .child(if self.floating {
                self.tool(
                    "device-dock",
                    IconName::PanelRight,
                    "Return to panel",
                    true,
                    |_, cx| cx.emit(DeviceEvent::Dock),
                    cx,
                )
            } else {
                self.tool(
                    "device-float",
                    IconName::PictureInPicture2,
                    "Float device over chat",
                    true,
                    |_, cx| cx.emit(DeviceEvent::Float),
                    cx,
                )
            })
            // A leased phone is given back; a plugged in one can't be turned off.
            .when(pooled || !device.physical, |header| {
                header.child(self.tool(
                    power_id,
                    IconName::Power,
                    power,
                    idle,
                    |this, cx| {
                        if let Some(device) = this.device.clone() {
                            this.power_off(device, cx);
                        }
                    },
                    cx,
                ))
            })
            .child(close)
            .into_any_element()
    }

    /// The first-time setup. Nothing is downloaded before "Enable".
    fn render_setup(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let note = |text: SharedString| {
            div()
                .text_sm()
                .text_color(palette.text_secondary)
                .child(text)
        };
        let heading = |text: &'static str| div().pt_3().text_sm().font_medium().child(text);
        v_flex()
            .id("device-setup")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_2()
            .items_start()
            .child(div().font_medium().child("Set up devices"))
            .child(note(
                "Review what runs on this environment before using simulators and emulators."
                    .into(),
            ))
            .child(heading("Device hub"))
            .map(|setup| {
                if self.hub_ready {
                    setup.child(note("Device hub is ready.".into()))
                } else {
                    setup
                        .child(note(
                            format!(
                                "Enable this environment to open simulators and emulators. Perihelion \
                                 downloads expo-device-hub {DEVICE_HUB_VERSION} from npm into its \
                                 own data folder and runs it on this computer only. It needs \
                                 Node.js 22.12 or newer."
                            )
                            .into(),
                        ))
                        .child(
                            Button::new("device-enable")
                                .small()
                                .primary()
                                .label("Enable the device hub")
                                .disabled(self.busy.is_some())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.save(|settings| settings.use_devices = true, cx) {
                                        this.refresh(cx);
                                    }
                                })),
                        )
                }
            })
            .when(self.hub_ready, |setup| {
                setup
                    .child(heading("Simulators"))
                    .child(note(
                        "You can use either platform. Fixing a missing platform does not block \
                         the other one."
                            .into(),
                    ))
                    .children(self.report.iter().flat_map(|report| {
                        let devices = self.listing.as_ref().map_or(&[][..], |l| &l.devices);
                        platform_messages(report, devices).map(|text| note(text.into()))
                    }))
                    .child(
                        Button::new("device-check")
                            .small()
                            .label("Check again")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(heading("Agent access"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Switch::new("device-agents")
                                    .accessibility_label("Allow agent control")
                                    .checked(self.settings.agent_device_access)
                                    .disabled(
                                        self.engine
                                            .managed_policy()
                                            .is_some_and(|p| p.locks("agent_device_access")),
                                    )
                                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.save(|s| s.agent_device_access = on, cx);
                                    })),
                            )
                            .child(div().text_sm().child("Allow agent control")),
                    )
                    .child(note(
                        format!(
                            "Leave this off to keep manual device controls without giving agents \
                             access. With it on, the first use downloads agent-device {} from npm, \
                             and it applies when an agent session next starts.",
                            perihelion_engine::AGENT_DEVICE_VERSION
                        )
                        .into(),
                    ))
                    .child(
                        Button::new("device-setup-done")
                            .small()
                            .primary()
                            .label("Done")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save(|settings| settings.devices_set_up = true, cx);
                            })),
                    )
            })
            .into_any_element()
    }

    fn render_row(&self, ix: usize, device: &Device, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let sources = self.listing.as_ref().map_or(&[][..], |l| &l.sources);
        let mut detail = Vec::new();
        // With one source there is nothing to tell apart.
        if !sources.is_empty() {
            let label = sources.iter().find(|source| source.id == device.source);
            detail.push(label.map_or_else(|| "This machine".into(), |s| s.label.clone()));
        }
        detail.push(device.version.clone());
        if device.physical {
            detail.push("Physical".into());
        }
        detail.push(if device.booted { "Running" } else { "Stopped" }.into());
        let (open, stop) = (device.clone(), device.clone());
        let idle = self.busy.is_none();
        h_flex()
            .id(("device-row", ix))
            .test_support()
            .items_center()
            .gap_2()
            .py_1()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(device.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(palette.text_faint)
                            .child(detail.join(" · ")),
                    ),
            )
            .child(
                Button::new(("device-open", ix))
                    .small()
                    .label(if device.booted { "Open" } else { "Start" })
                    .accessibility_label(format!(
                        "{} {}",
                        if device.booted { "Open" } else { "Start" },
                        device.name
                    ))
                    .disabled(!idle)
                    .on_click(cx.listener(move |this, _, _, cx| this.open(open.clone(), cx))),
            )
            .when(device.booted && !device.physical, |row| {
                row.child(
                    Button::new(("device-stop", ix))
                        .ghost()
                        .small()
                        .label("Stop")
                        .accessibility_label(format!("Stop {}", device.name))
                        .disabled(!idle)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.power_off(stop.clone(), cx)),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let note = |text: String| {
            div()
                .text_sm()
                .text_color(palette.text_secondary)
                .child(text)
        };
        let mut list = v_flex()
            .id("device-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_1();
        let Some(listing) = &self.listing else {
            return list.into_any_element();
        };
        let loading = listing.sources.iter().any(|source| source.loading);
        if listing.devices.is_empty() && !loading && self.busy.is_none() {
            list = list.child(note(
                "No simulators or emulators were found on this environment.".into(),
            ));
        }
        for (platform, simulated, physical) in [
            (Platform::Ios, "iOS Simulators", "iOS Devices"),
            (Platform::Android, "Android Emulators", "Android Devices"),
        ] {
            let rows: Vec<(usize, &Device)> = listing
                .devices
                .iter()
                .enumerate()
                .filter(|(_, device)| device.platform == platform)
                .collect();
            if rows.is_empty() {
                continue;
            }
            let title = if rows.iter().any(|(_, device)| device.physical) {
                physical
            } else {
                simulated
            };
            list = list.child(div().pt_2().text_xs().font_medium().child(title));
            for (ix, device) in rows {
                list = list.child(self.render_row(ix, device, cx));
            }
        }
        if let Some(report) = &self.report {
            let has = |platform| listing.devices.iter().any(|d| d.platform == platform);
            if !has(Platform::Ios)
                && let Some(problem) = &report.ios_problem
            {
                list = list.child(note(problem.clone()));
            }
            if !has(Platform::Android) {
                list = list.child(note(report.android_problem.clone().unwrap_or_else(|| {
                    "No Android virtual devices found. Create one in Android Studio's Device \
                     Manager, then refresh."
                        .into()
                })));
            }
        }
        for (ix, source) in listing.sources.iter().enumerate() {
            if source.loading {
                list = list.child(note(format!("{}: Finding devices…", source.label)));
            } else if let Some(error) = &source.error {
                let id = source.id.clone();
                list = list.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(note(format!("{}: {error}", source.label)).min_w_0())
                        .child(
                            Button::new(("device-source-retry", ix))
                                .small()
                                .label("Retry")
                                .accessibility_label(format!("Retry {}", source.label))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.list_source(id.clone(), cx);
                                })),
                        ),
                );
            }
        }
        list.children(listing.all_warnings().map(note))
            .into_any_element()
    }

    fn render_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let body = div().flex_1().min_w_0().min_h_0().flex().flex_col();
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page
            && self.connected()
        {
            return body.child(page.clone()).into_any_element();
        }
        let text = |text: SharedString| {
            div()
                .text_sm()
                .text_color(palette.text_secondary)
                .child(text)
        };
        let body = body.items_center().justify_center().gap_2().p_3();
        if !self.connected() {
            let asking = self
                .device
                .as_ref()
                .is_some_and(|device| self.asking.contains_key(&device.source));
            return body
                .child(text("The device hub stopped.".into()))
                .child(
                    Button::new("device-reconnect")
                        .small()
                        .label("Reconnect")
                        .disabled(self.busy.is_some() || asking)
                        .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                )
                .into_any_element();
        }
        match (&self.page_error, &self.shot) {
            (Some(error), _) => body.child(text(error.clone())),
            (None, Some(shot)) if !WEB_VIEW => body.child(
                img(shot.image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
            (None, _) if !WEB_VIEW => body.child(text(
                "The live screen needs the macOS app. Save a screenshot to see the device.".into(),
            )),
            _ => body,
        }
        .into_any_element()
    }
}

/// What this computer can run, one line for iOS and one for Android.
pub fn platform_messages(report: &HostReport, devices: &[Device]) -> [String; 2] {
    let has = |platform| devices.iter().any(|device| device.platform == platform);
    let ios = match &report.ios_problem {
        Some(problem) => problem.clone(),
        None if has(Platform::Ios) => "Xcode and iOS Simulator are available.".into(),
        None => "Xcode is installed, but no iOS Simulator is available. Install a runtime in \
                 Xcode Settings → Components."
            .into(),
    };
    let android = match &report.android_problem {
        Some(problem) => problem.clone(),
        None if has(Platform::Android) => "The Android SDK is available.".into(),
        None => "The Android SDK is installed, but no Android device was found. Connect a phone \
                 with USB debugging on, or create a virtual device in Android Studio → Device \
                 Manager."
            .into(),
    };
    [ios, android]
}

impl Render for DeviceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_os = "macos")]
        self.ensure_page(window, cx);
        self.follow_app(window, cx);
        let header = self.render_header(cx);
        let status = self.render_action_status(window, cx);
        let body = if !self.set_up() {
            self.render_setup(cx)
        } else if self.device.is_some() {
            let screen = self.render_screen(cx);
            self.with_tools(screen, cx)
        } else {
            self.render_list(cx)
        };
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .child(header)
            .child(status)
            .child(body)
    }
}

#[cfg(test)]
mod tests;

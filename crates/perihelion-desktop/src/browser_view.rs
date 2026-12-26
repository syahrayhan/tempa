//! Browser pane: a web page beside the chat, by default the open worktree's
//! running app, so the result is visible while the agent works.
//!
//! On macOS the page is a native `WKWebView` (through Wry and
//! `gpui-webview`). Elsewhere the pane shows the address and opens it in the
//! default browser. The owner picks the address, tells the pane when it is on
//! screen with [`BrowserView::set_shown`], and handles [`BrowserEvent`]s.
//!
//! Addresses on this machine wait until a server listens there, so pressing
//! Run and opening the pane in any order ends on the app rather than on an
//! error page. Errors the page logs (`console.error`, uncaught exceptions and
//! rejections) are collected so they can be handed to the agent.

#[cfg(target_os = "macos")]
mod agent_native;
#[cfg(any(target_os = "macos", test))]
mod annotate;
mod automation;
pub(crate) use automation::Picture;
#[cfg(target_os = "macos")]
pub(crate) mod data_store;
pub(crate) mod element_context;
#[cfg(target_os = "macos")]
mod find;
pub(crate) mod keys;
#[cfg(target_os = "macos")]
mod native_js;
mod profile;
#[cfg(target_os = "macos")]
mod record;
#[cfg(target_os = "macos")]
pub(crate) use record::finish_recordings_on_quit;
pub(crate) mod size_fields;
#[cfg(target_os = "macos")]
mod video;
mod viewport;
#[cfg(target_os = "macos")]
pub(crate) mod visual_page;
#[cfg(target_os = "macos")]
mod visual_review;
#[cfg(target_os = "macos")]
use element_context::ElementPick;

use crate::motion::Button;
use std::cell::Cell;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs as _};
use std::rc::Rc;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    AppSettings, BrowserAppearance, BrowserViewport, address_or_search, local_endpoint,
};
#[cfg(target_os = "macos")]
use {
    perihelion_core::{ProjectId, ThreadId},
    std::path::PathBuf,
};

use crate::theme;

/// How long the pane waits for a local server before giving up.
const WAIT_LIMIT: Duration = Duration::from_secs(180);
/// Pause between attempts to reach a local server.
const WAIT_STEP: Duration = Duration::from_millis(500);
/// Page errors kept per page; older ones are dropped.
const MAX_ERRORS: usize = 50;
/// Characters kept of one page error.
const MAX_ERROR_LEN: usize = 2_000;

/// Reports page errors to the pane through Wry's IPC channel. Runs before the
/// page's own scripts in every main-frame document.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ERROR_HOOK: &str = r#"(() => {
  if (window.__perihelionErrors) return;
  window.__perihelionErrors = true;
  const send = (kind, text) => {
    try { window.ipc.postMessage(JSON.stringify({ kind, text: String(text) })); } catch (_) {}
  };
  const show = (value) => {
    if (value instanceof Error) return value.stack || String(value);
    if (value && typeof value === "object") {
      try { return JSON.stringify(value); } catch (_) { return String(value); }
    }
    return String(value);
  };
  const original = console.error;
  console.error = function (...args) {
    send("console", args.map(show).join(" "));
    return original.apply(this, args);
  };
  window.addEventListener("error", (event) => {
    if (event.error) send("error", show(event.error));
    else if (event.message) send("error", `${event.message} (${event.filename}:${event.lineno})`);
  });
  window.addEventListener("unhandledrejection", (event) => send("rejection", show(event.reason)));
})();"#;

/// Events a [`BrowserView`] emits for its owner.
#[derive(Clone, Debug)]
pub enum BrowserEvent {
    #[allow(dead_code)]
    Close,
    /// The user typed an address or followed a link to `url`.
    Navigated(String),
    /// Put this text in the composer, such as the page's errors.
    SendToChat(String),
    /// Why the page on show was not handed to the system, for the window to say.
    Refused(String),
    /// Something the pane could not do, for the window to say.
    #[cfg(target_os = "macos")]
    Failed(&'static str),
    /// Insert a reviewed structure-only description into this thread's draft.
    #[cfg(target_os = "macos")]
    InsertElementContext {
        thread: ThreadId,
        origin: String,
        text: String,
    },
    /// A picture of a box the user drew on the preview, for this thread's draft.
    #[cfg(target_os = "macos")]
    Annotation {
        thread: ThreadId,
        origin: String,
        png: Vec<u8>,
        text: String,
    },
    #[cfg(target_os = "macos")]
    RecordingStarted(async_channel::Receiver<Result<PathBuf, String>>),
    /// Go back to the worktree's own app.
    Home,
    /// The user took or released an agent's tab.
    ControlChanged,
}

/// What the pane is doing with its address.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// No address yet.
    Empty,
    /// The address is on this machine and nothing listens there yet.
    Waiting,
    /// Waited [`WAIT_LIMIT`] and still nothing listened.
    NotListening,
    /// The page is loaded (or, without an embedded view, ready to open).
    Showing,
}

/// Something the page reported from a Wry callback.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum PageMessage {
    Started,
    Finished(String),
    Error(String),
    /// The page asked for a new window; it opens in the pane instead.
    OpenHere(String),
    /// A browser shortcut pressed while the page had the keyboard.
    Shortcut(keys::PageKey),
    /// What a find on page reported.
    #[cfg(target_os = "macos")]
    Found {
        request: u64,
        result: Option<String>,
    },
    /// The user clicked or typed into the page.
    Human,
    /// Delivered only by the isolated native WebKit completion, never page IPC.
    #[cfg(target_os = "macos")]
    RegionPicked {
        request: u64,
        json: Option<String>,
    },
    #[cfg(target_os = "macos")]
    ElementPicked {
        request: u64,
        text: Option<String>,
    },
}

/// The native features can only operate within this thread's configured preview.
#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PreviewScope {
    pub(crate) project: ProjectId,
    pub(crate) thread: ThreadId,
    pub(crate) worktree: PathBuf,
    pub(crate) origin: String,
}

/// The browser pane.
pub struct BrowserView {
    address: gpui_kit::Entity<InputState>,
    /// The page shown or waited for.
    url: Option<String>,
    phase: Phase,
    loading: bool,
    /// Errors the current page reported, oldest first.
    errors: Vec<String>,
    /// The owner has the pane on screen and nothing covers it.
    shown: bool,
    /// Text for the address bar, applied at the next render (which has the window).
    pending_address: Option<String>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    messages: Sender<PageMessage>,
    #[cfg(target_os = "macos")]
    page: Option<gpui_kit::Entity<gpui_webview::WebView>>,
    /// The address last handed to the page.
    #[cfg(target_os = "macos")]
    requested: Option<String>,
    /// Where the address bar sends text that is not an address.
    search_url: String,
    /// The color scheme pages are told to prefer.
    appearance: BrowserAppearance,
    /// The one last handed to the page.
    #[cfg(target_os = "macos")]
    applied_appearance: Option<BrowserAppearance>,
    /// Why the native page could not be created, if it failed.
    page_error: Option<SharedString>,
    #[cfg(target_os = "macos")]
    preview_scope: Option<PreviewScope>,
    #[cfg(target_os = "macos")]
    visual_review: visual_review::Review,
    #[cfg(target_os = "macos")]
    capture_task: Task<()>,
    #[cfg(target_os = "macos")]
    element_pick: ElementPick,
    #[cfg(target_os = "macos")]
    element_request: u64,
    #[cfg(target_os = "macos")]
    annotating: Option<annotate::Annotating>,
    #[cfg(target_os = "macos")]
    annotation_task: Task<()>,
    #[cfg(target_os = "macos")]
    record_options: record::Options,
    #[cfg(target_os = "macos")]
    recording: Option<record::Recording>,
    /// The chat this pane is on screen for, as its owner last said.
    #[cfg(target_os = "macos")]
    on_screen_for: Option<ThreadId>,
    /// The pane's own focus, so its shortcuts work after a toolbar click.
    focus_handle: FocusHandle,
    #[cfg(target_os = "macos")]
    find: Option<find::Find>,
    /// The page asked for find on page; opened at the next render.
    pending_find: bool,
    /// Set for a tab an agent drives.
    agent: Option<automation::AgentState>,
    #[cfg(target_os = "macos")]
    panel_guard: Option<objc2::rc::Retained<agent_native::PanelGuard>>,
    /// The page floats over the chat.
    floating: bool,
    /// Focus the address bar at the next render.
    pending_focus_address: bool,
    /// Page zoom in percent, and the setting it started from.
    zoom: u16,
    default_zoom: u16,
    /// The page zoom last handed to the page.
    #[cfg(target_os = "macos")]
    applied_zoom: Option<f64>,
    /// The size pages are laid out at, and the setting it started from.
    viewport: BrowserViewport,
    resizing: Option<viewport::Drag>,
    default_viewport: BrowserViewport,
    /// What the page has room for, measured while painting.
    area: Rc<Cell<(f32, f32)>>,
    size_fields: size_fields::SizeFields,
    /// The device list is open.
    picking_device: bool,
    profiles: profile::Profiles,
    _wait: Task<()>,
    _listen: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BrowserEvent> for BrowserView {}

impl BrowserView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter URL"));
        let subscription = cx.subscribe_in(
            &address,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let typed = address_or_search(&input.read(cx).value(), &this.search_url);
                    if let Some(typed) = typed {
                        this.navigate(typed.clone(), cx);
                        cx.emit(BrowserEvent::Navigated(typed));
                    }
                }
            },
        );
        let (messages, inbox) = async_channel::unbounded();
        let listen = cx.spawn(async move |this, cx| listen(this, inbox, cx).await);
        Self {
            address,
            url: None,
            phase: Phase::Empty,
            loading: false,
            errors: Vec::new(),
            shown: false,
            pending_address: None,
            messages,
            #[cfg(target_os = "macos")]
            page: None,
            #[cfg(target_os = "macos")]
            requested: None,
            search_url: AppSettings::default().search_url_template().to_owned(),
            appearance: BrowserAppearance::System,
            #[cfg(target_os = "macos")]
            applied_appearance: None,
            page_error: None,
            #[cfg(target_os = "macos")]
            preview_scope: None,
            #[cfg(target_os = "macos")]
            visual_review: visual_review::Review::default(),
            #[cfg(target_os = "macos")]
            capture_task: Task::ready(()),
            #[cfg(target_os = "macos")]
            element_pick: ElementPick::Idle,
            #[cfg(target_os = "macos")]
            element_request: 0,
            #[cfg(target_os = "macos")]
            annotating: None,
            #[cfg(target_os = "macos")]
            annotation_task: Task::ready(()),
            #[cfg(target_os = "macos")]
            record_options: record::Options::default(),
            #[cfg(target_os = "macos")]
            recording: None,
            #[cfg(target_os = "macos")]
            on_screen_for: None,
            focus_handle: cx.focus_handle(),
            #[cfg(target_os = "macos")]
            find: None,
            pending_find: false,
            agent: None,
            #[cfg(target_os = "macos")]
            panel_guard: None,
            floating: false,
            pending_focus_address: false,
            zoom: 100,
            default_zoom: 100,
            #[cfg(target_os = "macos")]
            applied_zoom: None,
            viewport: BrowserViewport::Fill,
            resizing: None,
            default_viewport: BrowserViewport::Fill,
            area: Rc::default(),
            size_fields: size_fields::SizeFields::new(window, cx, Self::set_viewport),
            picking_device: false,
            profiles: Default::default(),
            _wait: Task::ready(()),
            _listen: listen,
            _subscriptions: vec![subscription],
        }
    }

    /// The page shown or waited for.
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    pub(crate) fn is_shown(&self) -> bool {
        self.shown
    }

    /// Shows `url`. An address on this machine is loaded once a server
    /// listens there; until then the pane says it is waiting.
    pub fn navigate(&mut self, url: String, cx: &mut Context<Self>) {
        if self.url.as_deref() == Some(url.as_str()) && self.phase != Phase::NotListening {
            return;
        }
        self.reset_element_pick(cx);
        self.pause_visual_review();
        self.pending_address = Some(url.clone());
        self.url = Some(url.clone());
        self.errors.clear();
        self.wait_or_show(url, cx);
        cx.notify();
    }

    /// Loads the current address again, waiting for its server if needed.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.url.clone() else { return };
        self.reset_element_pick(cx);
        self.pause_visual_review();
        self.errors.clear();
        if self.phase != Phase::Showing {
            self.wait_or_show(url, cx);
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            self.loading = page.read(cx).raw().reload().is_ok();
        }
        cx.notify();
    }

    /// Takes over the Browser settings. A zoom chosen in the pane stays until
    /// the default changes.
    pub fn apply_settings(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        self.follow_profiles(settings, cx);
        #[cfg(target_os = "macos")]
        self.follow_recording_settings(settings);
        if self.default_zoom != settings.browser_zoom {
            self.default_zoom = settings.browser_zoom;
            self.set_zoom(settings.browser_zoom, cx);
        }
        if self.default_viewport != settings.browser_viewport {
            self.default_viewport = settings.browser_viewport.clone();
            self.set_viewport(settings.browser_viewport.clone(), cx);
        }
        if self.search_url != settings.search_url_template() {
            self.search_url = settings.search_url_template().to_owned();
        }
        if self.appearance != settings.browser_appearance {
            self.appearance = settings.browser_appearance;
            cx.notify();
        }
    }

    fn set_zoom(&mut self, percent: u16, cx: &mut Context<Self>) {
        if self.zoom != percent {
            self.zoom = percent;
            cx.notify();
        }
    }

    /// Whether the owner has the pane on screen with nothing above it. The
    /// native page draws over GPUI, so it is hidden whenever this is false.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if !shown {
            self.reset_element_pick(cx);
            self.pause_visual_review();
        }
        self.sync_native(cx);
        cx.notify();
    }

    fn wait_or_show(&mut self, url: String, cx: &mut Context<Self>) {
        let Some(endpoint) = local_endpoint(&url) else {
            self._wait = Task::ready(());
            self.show_page(cx);
            return;
        };
        self.phase = Phase::Waiting;
        self.sync_native(cx);
        self._wait = cx.spawn(async move |this, cx| {
            let attempts = (WAIT_LIMIT.as_millis() / WAIT_STEP.as_millis()).max(1);
            for attempt in 0..attempts {
                let endpoint = endpoint.clone();
                let listening = cx
                    .background_spawn(async move { is_listening(&endpoint) })
                    .await;
                if listening {
                    let _ = this.update(cx, |this, cx| {
                        if this.url.as_deref() == Some(url.as_str()) {
                            this.show_page(cx);
                        }
                    });
                    return;
                }
                if attempt + 1 < attempts {
                    cx.background_executor().timer(WAIT_STEP).await;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.url.as_deref() == Some(url.as_str()) {
                    this.phase = Phase::NotListening;
                    cx.notify();
                }
            });
        });
    }

    fn show_page(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Showing;
        #[cfg(target_os = "macos")]
        {
            // The page is created or pointed at the address in `render`, which
            // has the window. A page already on this address is reloaded so a
            // server that just came up replaces the error it showed before.
            if self.requested == self.url
                && let Some(page) = &self.page
            {
                let _ = page.read(cx).raw().reload();
            }
            self.requested = None;
        }
        self.sync_native(cx);
        cx.notify();
    }

    /// Shows or hides the native page to match [`Self::shown`] and the phase.
    fn sync_native(&mut self, cx: &mut Context<Self>) {
        // An agent's page is moved off screen instead, so it keeps drawing.
        if self.agent.is_some() && !self.shown {
            return self.sync_hidden(cx);
        }
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            let visible =
                self.shown && self.phase == Phase::Showing && !self.visual_review.comparing;
            if page.read(cx).visible() != visible {
                page.update(cx, |page, _| {
                    if let Err(error) = page.set_visible(visible) {
                        log::warn!("browser pane visibility: {error}");
                    }
                });
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }

    fn on_message(&mut self, message: PageMessage, cx: &mut Context<Self>) {
        match message {
            PageMessage::Started => {
                self.reset_element_pick(cx);
                self.pause_visual_review();
                #[cfg(target_os = "macos")]
                self.recording_page_left();
                self.loading = true;
                self.errors.clear();
            }
            PageMessage::Finished(url) => {
                self.loading = false;
                #[cfg(target_os = "macos")]
                self.find_in_page("start", cx);
                #[cfg(target_os = "macos")]
                self.recording_page_loaded(cx);
                if !url.is_empty()
                    && url != "about:blank"
                    && !self
                        .url
                        .as_deref()
                        .is_some_and(|current| perihelion_engine::same_page(current, &url))
                {
                    #[cfg(target_os = "macos")]
                    {
                        self.requested = Some(url.clone());
                    }
                    self.url = Some(url.clone());
                    self.pending_address = Some(url.clone());
                    cx.emit(BrowserEvent::Navigated(url));
                }
            }
            PageMessage::Error(text) => {
                let text: String = text.chars().take(MAX_ERROR_LEN).collect();
                if self.errors.last() != Some(&text) {
                    self.errors.push(text);
                    if self.errors.len() > MAX_ERRORS {
                        self.errors.remove(0);
                    }
                }
            }
            #[cfg(target_os = "macos")]
            PageMessage::ElementPicked { request, text } => {
                let page = self.eligible_element_page(cx);
                self.element_pick.complete(request, page, text);
            }
            #[cfg(target_os = "macos")]
            PageMessage::RegionPicked { request, json } => self.region_picked(request, json, cx),
            PageMessage::Shortcut(key) => {
                let has_keyboard = self.page_has_keyboard(cx);
                self.page_shortcut(key, has_keyboard, cx);
            }
            #[cfg(target_os = "macos")]
            PageMessage::Found { request, result } => self.found(request, result),
            PageMessage::OpenHere(url) if self.agent.is_some() => {
                if perihelion_engine::page_url_allowed(&url) {
                    self.url = Some(url.clone());
                    self.pending_address = Some(url);
                    self.phase = Phase::Showing;
                    #[cfg(target_os = "macos")]
                    self.sync_page(cx);
                }
            }
            PageMessage::OpenHere(url) => {
                self.navigate(url.clone(), cx);
                cx.emit(BrowserEvent::Navigated(url));
            }
            PageMessage::Human => self.human_input(),
        }
        cx.notify();
    }

    /// The page's errors as a message for the agent.
    fn errors_message(&self) -> String {
        let url = self.url.as_deref().unwrap_or("the page");
        let mut text = format!(
            "The page {url} logged {} error(s) in the browser pane:\n\n```\n",
            self.errors.len()
        );
        for error in &self.errors {
            text.push_str(error.trim_end());
            text.push('\n');
        }
        text.push_str("```\n");
        text
    }

    #[cfg(target_os = "macos")]
    fn ensure_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page.is_some() || self.page_error.is_some() || self.phase != Phase::Showing {
            return;
        }
        let messages = self.messages.clone();
        let loads = messages.clone();
        let windows = messages.clone();
        let builder = wry::WebViewBuilder::new()
            .with_devtools(true)
            .with_initialization_script(ERROR_HOOK)
            .with_initialization_script(keys::KEY_HOOK)
            .with_ipc_handler(move |request| {
                if let Some(key) = keys::page_key(request.body()) {
                    let _ = messages.try_send(PageMessage::Shortcut(key));
                } else if let Some(text) = page_error(request.body()) {
                    let _ = messages.try_send(PageMessage::Error(text));
                }
            })
            .with_on_page_load_handler(move |event, url| {
                let message = match event {
                    wry::PageLoadEvent::Started => PageMessage::Started,
                    wry::PageLoadEvent::Finished => PageMessage::Finished(url),
                };
                let _ = loads.try_send(message);
            })
            .with_new_window_req_handler(move |url, _| {
                let _ = windows.try_send(PageMessage::OpenHere(url));
                wry::NewWindowResponse::Deny
            });
        let builder = data_store::in_profile(builder, self.profiles.current());
        // An agent's tab: the web only, and nothing that asks the user.
        let builder = if self.agent.is_some() {
            builder
                .with_navigation_handler(|url| perihelion_engine::page_url_allowed(&url))
                .with_permission_handler(|_| wry::PermissionResponse::Deny)
                .with_download_started_handler(|_, _| false)
                .with_focused(false)
        } else {
            // Without a handler wry grants the microphone and camera to any
            // page; this makes WebKit ask.
            builder.with_permission_handler(|_| wry::PermissionResponse::Default)
        };
        match gpui_webview::WebView::build(builder, window, cx) {
            Ok(page) => {
                if let Some(agent) = &self.agent {
                    self.panel_guard =
                        agent_native::guard(page.raw(), agent.taken.clone(), self.messages.clone());
                    // Without it, a page could stop the app with a file panel.
                    if self.panel_guard.is_none() {
                        self.page_error = Some("The web view could not be guarded.".into());
                        return;
                    }
                }
                let page = cx.new(|_| page);
                self.page = Some(page);
                self.requested = None;
                self.applied_appearance = None;
                self.applied_zoom = None;
            }
            Err(error) => {
                log::warn!("creating the browser pane's web view: {error}");
                self.page_error = Some(format!("The web view could not start: {error}").into());
            }
        }
    }

    /// Points the page at the current address, zoom and color scheme.
    #[cfg(target_os = "macos")]
    fn sync_page(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        if self.phase == Phase::Showing && self.requested != self.url {
            if let Some(url) = self.url.clone() {
                page.update(cx, |page, _| page.load_url(&url));
                self.loading = true;
            }
            self.requested = self.url.clone();
        }
        let zoom = self.page_zoom();
        if self.applied_zoom != Some(zoom) {
            self.applied_zoom = Some(zoom);
            if let Err(error) = page.read(cx).set_zoom(zoom) {
                log::debug!("browser pane zoom: {error}");
            }
        }
        if self.applied_appearance != Some(self.appearance) {
            self.applied_appearance = Some(self.appearance);
            let theme = match self.appearance {
                BrowserAppearance::System => wry::Theme::Auto,
                BrowserAppearance::Light => wry::Theme::Light,
                BrowserAppearance::Dark => wry::Theme::Dark,
            };
            if let Err(error) = page.read(cx).set_theme(theme) {
                log::debug!("browser pane theme: {error}");
            }
        }
        self.sync_native(cx);
    }

    #[cfg(not(target_os = "macos"))]
    fn reset_element_pick(&mut self, _: &mut Context<Self>) {}

    #[cfg(not(target_os = "macos"))]
    fn pause_visual_review(&mut self) {}

    #[cfg(not(target_os = "macos"))]
    fn annotate_button(&self, _: &mut Context<Self>) -> Option<Button> {
        None
    }

    #[cfg(target_os = "macos")]
    fn toolbar_record_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        Some(self.record_button(cx))
    }

    #[cfg(not(target_os = "macos"))]
    fn toolbar_record_button(&self, _: &mut Context<Self>) -> Option<Button> {
        None
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_page = self.phase == Phase::Showing && self.url.is_some();
        let embedded = cfg!(target_os = "macos");
        h_flex()
            .h(theme::layout::subbar_h())
            .gap_2()
            .px_3()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("browser-back")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back")
                    .disabled(!(has_page && embedded))
                    .on_click(cx.listener(|this, _, _, cx| this.history(false, cx))),
            )
            .child(
                Button::new("browser-forward")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowRight)
                    .accessibility_label("Forward")
                    .disabled(!(has_page && embedded))
                    .on_click(cx.listener(|this, _, _, cx| this.history(true, cx))),
            )
            .child(
                Button::new("browser-reload")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .accessibility_label("Reload")
                    .disabled(self.url.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.address).px_3()),
            )
            .when(self.zoom != 100, |this| {
                this.child(
                    Button::new("browser-zoom-reset")
                        .ghost()
                        .xsmall()
                        .label(format!("{}%", self.zoom))
                        .accessibility_label("Reset zoom")
                        .on_click(cx.listener(|this, _, _, cx| this.set_zoom(100, cx))),
                )
            })
            .when(embedded, |this| this.child(self.profile_button(cx)))
            .when(embedded, |this| {
                let shown = self.viewport.size().is_some();
                this.child(
                    Button::new("browser-device-toggle")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Smartphone)
                        .toggled(shown)
                        .accessibility_label(if shown {
                            "Hide device toolbar"
                        } else {
                            "Show device toolbar"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_device_toolbar(cx))),
                )
                .child(
                    Button::new("browser-find")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Search)
                        .accessibility_label("Find in page")
                        .disabled(!has_page)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pending_find = true;
                            cx.notify();
                        })),
                )
                .children(self.annotate_button(cx))
            })
            .children(self.toolbar_record_button(cx))
            .child(
                Button::new("browser-home")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Play)
                    .accessibility_label("This worktree's app")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BrowserEvent::Home))),
            )
            .child(
                Button::new("browser-external")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .accessibility_label("Open in your browser")
                    .disabled(self.url.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_outside(cx);
                    })),
            )
            .into_any_element()
    }

    /// Hands the page on show to the default browser.
    fn open_outside(&mut self, cx: &mut Context<Self>) {
        let Some(url) = &self.url else { return };
        // A page file, as "Open in the preview browser" loads it, opens in a browser too.
        // A page may have led elsewhere, so no other kind of file does.
        let page = url::Url::parse(url).is_ok_and(|url| {
            let path = url.path().to_ascii_lowercase();
            url.scheme() == "file" && (path.ends_with(".html") || path.ends_with(".htm"))
        });
        if page {
            cx.open_url(url);
        } else if let Err(reason) = crate::links::open_url(url, cx) {
            cx.emit(BrowserEvent::Refused(reason));
        }
    }

    fn history(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.reset_element_pick(cx);
        self.pause_visual_review();
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            let raw = page.read(cx).raw();
            let result = if forward {
                raw.go_forward()
            } else {
                raw.go_back()
            };
            if let Err(error) = result {
                log::debug!("browser pane history: {error}");
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (forward, cx);
    }

    /// The error strip under the toolbar: how many errors the page logged and
    /// a button that hands them to the agent.
    fn render_errors(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.errors.is_empty() {
            return None;
        }
        let count = self.errors.len();
        let last = self
            .errors
            .last()
            .and_then(|error| error.lines().next())
            .unwrap_or_default()
            .to_owned();
        Some(
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().danger.opacity(0.08))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .small()
                        .text_color(cx.theme().danger),
                )
                .child(div().flex_1().min_w_0().text_xs().truncate().child(format!(
                    "{count} page error{}: {last}",
                    if count == 1 { "" } else { "s" }
                )))
                .child(
                    Button::new("browser-send-errors")
                        .ghost()
                        .xsmall()
                        .icon(IconName::MessageSquare)
                        .label("Send to chat")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let text = this.errors_message();
                            cx.emit(BrowserEvent::SendToChat(text));
                        })),
                )
                .child(
                    Button::new("browser-clear-errors")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label("Dismiss the errors")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.errors.clear();
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// What fills the pane when no page is on screen.
    fn render_placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let url = self.url.clone().unwrap_or_default();
        let (spinner, title, detail): (bool, String, String) = match &self.phase {
            Phase::Empty => (
                false,
                "No page yet".into(),
                "Press Run to start this worktree's app, or type an address above.".into(),
            ),
            Phase::Waiting => (
                true,
                format!("Waiting for {url}"),
                "The page opens as soon as the server answers. Press Run if it isn't started."
                    .into(),
            ),
            Phase::NotListening => (
                false,
                format!("Nothing answered at {url}"),
                "Start the server with Run, then press Reload.".into(),
            ),
            Phase::Showing => match &self.page_error {
                Some(error) => (
                    false,
                    "The page can't be shown here".into(),
                    error.to_string(),
                ),
                None => (
                    false,
                    url.clone(),
                    "The embedded browser is available on macOS. Here the page opens in your \
                     default browser."
                        .into(),
                ),
            },
        };
        let open_external = self.phase == Phase::Showing && self.url.is_some();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .py_8()
            .text_center()
            .child(if spinner {
                Spinner::new().into_any_element()
            } else {
                Icon::new(IconName::Globe)
                    .size(px(28.))
                    .text_color(muted)
                    .into_any_element()
            })
            .child(div().text_sm().font_semibold().child(title))
            .child(
                div()
                    .max_w(px(360.))
                    .text_xs()
                    .text_color(muted)
                    .child(detail),
            )
            .when(open_external, |this| {
                this.child(
                    Button::new("browser-open-default")
                        .small()
                        .icon(IconName::ExternalLink)
                        .label("Open in browser")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_outside(cx);
                        })),
                )
            })
            .into_any_element()
    }
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(text) = self.pending_address.take() {
            self.address
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
        if std::mem::take(&mut self.pending_find) {
            #[cfg(target_os = "macos")]
            self.open_find(window, cx);
        }
        if std::mem::take(&mut self.pending_focus_address) {
            self.focus_address(window, cx);
        }
        #[cfg(target_os = "macos")]
        {
            self.ensure_page(window, cx);
            self.sync_page(cx);
            let current = self.eligible_element_page(cx);
            if self.element_pick.stale(current.as_ref())
                || self
                    .annotating
                    .as_ref()
                    .is_some_and(|a| current.as_ref() != Some(&a.page))
            {
                self.reset_element_pick(cx);
            }
        }
        #[cfg(target_os = "macos")]
        let page = self.page.clone().filter(|_| {
            self.phase == Phase::Showing
                && self.page_error.is_none()
                && !self.visual_review.comparing
        });
        #[cfg(not(target_os = "macos"))]
        let page: Option<AnyElement> = None;
        // A floating page is the page alone.
        let full = !self.floating;
        let control = self.render_control(cx);
        let toolbar = full.then(|| self.render_toolbar(cx));
        let errors = self.render_errors(cx).filter(|_| full);
        #[cfg(target_os = "macos")]
        let element_picker = if self.visual_review.comparing {
            None
        } else {
            self.render_element_picker(cx)
        };
        let device_toolbar = self.render_device_toolbar(window, cx).filter(|_| full);
        let body = match page {
            Some(page) => self.frame_page(page, cx),
            None => self.render_placeholder(cx),
        };
        #[cfg(target_os = "macos")]
        let body = self.render_visual_comparison(cx).unwrap_or(body);
        let pane = v_flex()
            .id("browser-pane")
            .size_full()
            .bg(cx.theme().background)
            .track_focus(&self.focus_handle)
            .key_context(keys::KEY_CONTEXT);
        let pane = self
            .pane_actions(pane, cx)
            .children(control)
            .children(toolbar)
            .children(errors)
            .children(device_toolbar)
            .children(self.render_profile_list(cx).filter(|_| full));
        #[cfg(target_os = "macos")]
        let pane = pane.children(self.render_find(cx));
        #[cfg(target_os = "macos")]
        let pane = pane
            .children(element_picker)
            .children(self.render_visual_review_controls(cx));
        pane.child(div().relative().flex_1().min_h_0().child(body).when(
            self.loading && self.phase == Phase::Showing,
            |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(cx.theme().primary),
                )
            },
        ))
    }
}

/// Feeds [`PageMessage`]s from Wry's callbacks into the view.
async fn listen(
    this: gpui_kit::WeakEntity<BrowserView>,
    inbox: Receiver<PageMessage>,
    cx: &mut gpui_kit::AsyncApp,
) {
    while let Ok(message) = inbox.recv().await {
        if this
            .update(cx, |this, cx| this.on_message(message, cx))
            .is_err()
        {
            break;
        }
    }
}

/// The site of `url`, to name the pane by.
pub(crate) fn host(url: &str) -> Option<SharedString> {
    let host = url.split_once("://")?.1.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then(|| host.to_owned().into())
}

/// The text of an error the page reported over IPC, if the message is one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn page_error(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let kind = value.get("kind")?.as_str()?;
    let text = value.get("text")?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    let prefix = match kind {
        "rejection" => "Unhandled rejection: ",
        "error" => "Uncaught: ",
        _ => "",
    };
    Some(format!("{prefix}{text}"))
}

/// Whether a server accepts connections at `endpoint`.
pub(crate) fn is_listening((host, port): &(String, u16)) -> bool {
    let addrs: Vec<SocketAddr> = match (host.as_str(), *port).to_socket_addrs() {
        Ok(addrs) => addrs.collect(),
        Err(_) => return false,
    };
    addrs
        .iter()
        .any(|addr| TcpStream::connect_timeout(addr, Duration::from_millis(300)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_errors_are_read_from_ipc_messages() {
        assert_eq!(
            page_error(r#"{"kind":"console","text":"boom"}"#).as_deref(),
            Some("boom")
        );
        assert_eq!(
            page_error(r#"{"kind":"rejection","text":"nope"}"#).as_deref(),
            Some("Unhandled rejection: nope")
        );
        assert_eq!(
            page_error(r#"{"kind":"error","text":"TypeError: x"}"#).as_deref(),
            Some("Uncaught: TypeError: x")
        );
        assert_eq!(page_error(r#"{"kind":"console","text":"  "}"#), None);
        assert_eq!(page_error("not json"), None);
    }

    #[test]
    fn a_closed_port_is_not_listening() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(is_listening(&("127.0.0.1".into(), port)));
        drop(listener);
        assert!(!is_listening(&("127.0.0.1".into(), port)));
    }
}

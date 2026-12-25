//! A tab an agent drives: how it differs from the user's pane, and the calls
//! into its page. Nothing here waits on the UI thread; answers arrive on a
//! channel.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use perihelion_engine::{BrowserAppearance, BrowserViewport};

use super::{BrowserEvent, BrowserView, Phase};
use crate::motion::Button;
use crate::theme;

#[cfg(target_os = "macos")]
const SCRIPT: &str = include_str!("automation.js");
/// How long the user's own click or key keeps the page, as T3 Code does.
const HUMAN_HOLD: Duration = Duration::from_millis(750);
/// The size a page is laid out at while it floats or is off screen and no
/// size was asked for.
pub(super) const BACKGROUND_SIZE: (u16, u16) = (1280, 800);
/// Longest answer a page script may hand back.
#[cfg(target_os = "macos")]
const MAX_SCRIPT_RESULT: usize = 2 * 1024 * 1024;

/// A picture of the page, to be encoded away from the UI thread.
#[cfg(target_os = "macos")]
pub(crate) struct Picture(pub(crate) objc2::rc::Retained<objc2_app_kit::NSImage>);
// SAFETY: a snapshot is made for one reader and never changed; whoever holds it
// is the only one to touch it, and Cocoa's reference count is atomic.
#[cfg(target_os = "macos")]
unsafe impl Send for Picture {}
#[cfg(not(target_os = "macos"))]
pub(crate) type Picture = ();

/// What makes a tab an agent's.
#[derive(Default)]
pub(crate) struct AgentState {
    /// The user took control and has not released it. Shared with the page,
    /// which only then lets a file panel open.
    pub(crate) taken: Rc<Cell<bool>>,
    /// The user clicked or typed into the page until this.
    human_until: Option<Instant>,
    /// Requests of the agent that are changing the page now.
    pub(crate) acting: u32,
}

impl BrowserView {
    /// Makes this view a tab an agent drives, before it loads anything.
    pub(crate) fn for_agent(&mut self) {
        self.agent = Some(AgentState::default());
        self.shown = false;
    }

    /// Whether the user has the tab, so the agent may not change it.
    pub(crate) fn user_controls(&self) -> bool {
        self.agent.as_ref().is_some_and(|agent| {
            agent.taken.get()
                || agent
                    .human_until
                    .is_some_and(|until| Instant::now() < until)
        })
    }

    pub(super) fn human_input(&mut self) {
        if let Some(agent) = &mut self.agent {
            agent.human_until = Some(Instant::now() + HUMAN_HOLD);
        }
    }

    pub(crate) fn toggle_control(&mut self, cx: &mut Context<Self>) {
        if let Some(agent) = &mut self.agent {
            agent.taken.set(!agent.taken.get());
            agent.human_until = None;
            cx.notify();
        }
    }

    pub(crate) fn set_acting(&mut self, started: bool, cx: &mut Context<Self>) {
        if let Some(agent) = &mut self.agent {
            agent.acting = if started {
                agent.acting + 1
            } else {
                agent.acting.saturating_sub(1)
            };
            cx.notify();
        }
    }

    /// Floating over the chat: the page alone, scaled to the box.
    pub(crate) fn set_floating(&mut self, floating: bool, cx: &mut Context<Self>) {
        if self.floating != floating {
            self.floating = floating;
            cx.notify();
        }
    }

    /// The size the page is laid out at.
    pub(super) fn layout_size(&self) -> Option<(u16, u16)> {
        self.viewport
            .size()
            .or_else(|| self.floating.then_some(BACKGROUND_SIZE))
    }

    pub(crate) fn loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn viewport_setting(&self) -> &BrowserViewport {
        &self.viewport
    }

    pub(crate) fn page_errors(&self) -> &[String] {
        &self.errors
    }

    /// Why the page could not be made, if it could not.
    pub(crate) fn failure(&self) -> Option<String> {
        self.page_error.as_ref().map(ToString::to_string)
    }

    pub(crate) fn agent_resize(&mut self, viewport: BrowserViewport, cx: &mut Context<Self>) {
        self.set_viewport(viewport, cx);
        self.sync_hidden(cx);
    }

    pub(crate) fn set_appearance(&mut self, appearance: BrowserAppearance, cx: &mut Context<Self>) {
        self.appearance = appearance;
        #[cfg(target_os = "macos")]
        self.sync_page(cx);
        cx.notify();
    }

    /// Loads `url` in an agent's tab, on screen or not. No waiting for a local
    /// server: the request that asked has its own limit.
    pub(crate) fn agent_load(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.errors.clear();
        self.pending_address = Some(url.clone());
        self.url = Some(url);
        self.phase = Phase::Showing;
        #[cfg(target_os = "macos")]
        {
            self.requested = None;
            self.ensure_page(window, cx);
            self.sync_page(cx);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = window;
        cx.notify();
    }

    /// Keeps an agent's page that is not on screen laid out and drawing, far
    /// outside the window, so it can still be read and pictured.
    pub(super) fn sync_hidden(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(page) = self.page.clone() {
            let (width, height) = self.viewport.size().unwrap_or(BACKGROUND_SIZE);
            let zoom = f64::from(self.zoom) / 100.;
            if !self.shown {
                page.update(cx, |page, _| {
                    let rect = wry::Rect {
                        position: wry::dpi::LogicalPosition::new(-20_000., 0.).into(),
                        size: wry::dpi::LogicalSize::new(
                            f64::from(width) * zoom,
                            f64::from(height) * zoom,
                        )
                        .into(),
                    };
                    // Hidden first, which gives the keyboard back to Perihelion.
                    let moved = page
                        .set_visible(false)
                        .and_then(|()| page.set_visible(true))
                        .and_then(|()| page.set_bounds(rect));
                    if let Err(error) = moved {
                        log::warn!("browser tab in the background: {error}");
                    }
                });
                if self.applied_zoom != Some(zoom) {
                    self.applied_zoom = Some(zoom);
                    if let Err(error) = page.read(cx).set_zoom(zoom) {
                        log::debug!("browser tab zoom: {error}");
                    }
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }

    /// Runs the operation `op` of the page script.
    pub(crate) fn run_page(
        &self,
        op: &str,
        input: &serde_json::Value,
        cx: &Context<Self>,
    ) -> Receiver<Option<String>> {
        let (reply, answer) = async_channel::bounded(1);
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            let failed = reply.clone();
            let started = super::native_js::call_in(
                page.read(cx).raw(),
                false,
                MAX_SCRIPT_RESULT,
                SCRIPT,
                &[("op", op), ("input", &input.to_string())],
                move |text| {
                    let _ = reply.try_send(text);
                },
            );
            if !started {
                let _ = failed.try_send(None);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (op, input, cx, reply);
        answer
    }

    /// Runs the agent's JavaScript in the page's own world. The answer is
    /// `{"value":…}` or `{"error":…}`.
    pub(crate) fn evaluate(
        &self,
        expression: &str,
        await_promise: bool,
        cx: &Context<Self>,
    ) -> Receiver<Option<String>> {
        let (reply, answer) = async_channel::bounded(1);
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            let script = if await_promise {
                "try { const value = await (0, eval)(source); \
                 return JSON.stringify({value: value === undefined ? null : value}); } \
                 catch (error) { return JSON.stringify({error: String(error)}); }"
            } else {
                "try { const value = (0, eval)(source); \
                 return JSON.stringify({value: value === undefined ? null : value}); } \
                 catch (error) { return JSON.stringify({error: String(error)}); }"
            };
            let failed = reply.clone();
            let started = super::native_js::call_in(
                page.read(cx).raw(),
                true,
                MAX_SCRIPT_RESULT,
                script,
                &[("source", expression)],
                move |text| {
                    let _ = reply.try_send(text);
                },
            );
            if !started {
                let _ = failed.try_send(None);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (expression, await_promise, cx, reply);
        answer
    }

    /// The visible viewport. `width` is the page's own, so a page drawn small
    /// on screen is still sharp.
    pub(crate) fn picture(&self, width: f64, cx: &Context<Self>) -> Receiver<Option<Picture>> {
        let (reply, answer) = async_channel::bounded(1);
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            picture(page.read(cx).raw(), width, reply);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (width, cx, reply);
        answer
    }

    /// The line above an agent's tab: who has it, and the button to change that.
    pub(super) fn render_control(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let agent = self.agent.as_ref()?;
        let (said, live) = if agent.taken.get() {
            ("You control this tab", false)
        } else if agent.acting > 0 {
            ("Agent is using this tab", true)
        } else {
            ("Agent's tab", false)
        };
        let label = if agent.taken.get() {
            "Release control"
        } else {
            "Take control"
        };
        let colors = theme::palette(cx);
        Some(
            h_flex()
                .id("browser-control")
                .gap_2()
                .px_3()
                .py_1()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .id("browser-control-state")
                        .role(gpui_kit::Role::Status)
                        .aria_label(said)
                        .text_xs()
                        .text_color(if live {
                            colors.info
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(said),
                )
                .child(
                    Button::new("browser-take-control")
                        .outline()
                        .xsmall()
                        .label(label)
                        .accessibility_label(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_control(cx);
                            cx.emit(BrowserEvent::ControlChanged);
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(target_os = "macos")]
pub(super) fn picture(
    page: &wry::WebView,
    width: f64,
    reply: async_channel::Sender<Option<Picture>>,
) {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSImage;
    use objc2_foundation::{NSError, NSNumber};
    use objc2_web_kit::WKSnapshotConfiguration;
    use wry::WebViewExtMacOS as _;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // The default captures the visible viewport.
    let config = unsafe { WKSnapshotConfiguration::new(mtm) };
    if width >= 1. {
        let width = NSNumber::new_f64(width);
        unsafe { config.setSnapshotWidth(Some(&width)) };
    }
    let completion = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        // WebKit owns both until the block returns; only plain bytes leave it.
        let image = error
            .is_null()
            .then(|| unsafe { objc2::rc::Retained::retain(image) })
            .flatten();
        let _ = reply.try_send(image.map(Picture));
    });
    unsafe {
        page.webview()
            .takeSnapshotWithConfiguration_completionHandler(Some(&config), &completion);
    }
}

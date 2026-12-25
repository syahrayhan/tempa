//! Pages an agent published with `html_render`, drawn above its reply.
//!
//! In the chat each is a still picture of a web view that lives only while it
//! is drawn, one at a time, so any number of them scroll, clip and sit under
//! menus like the other rows. The page itself runs only full screen.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{WindowExt as _, h_flex};
use gpui_kit::{ClipboardItem, FocusHandle, RenderImage, Task, canvas, img};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::Arc;
use tempa_engine::{HTML_RENDER_MIN_HEIGHT, HtmlRender, html_render_of, visual_document};

/// Pictures kept, about four bytes a pixel.
const PICTURE_BYTES: usize = 192 << 20;
/// Visuals waiting for their picture; the oldest ask is dropped first.
const WAITING: usize = 16;

#[derive(Default)]
pub(super) struct Visuals {
    drawn: HashMap<ItemId, Drawn>,
    /// Newest last.
    waiting: Vec<Want>,
    drawing: Option<(ItemId, Look, Task<()>)>,
    pub(super) full: Option<FullScreen>,
    clock: Cell<u64>,
}

/// What a picture was taken for; another width or theme needs another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Look {
    width: u32,
    theme: u64,
}

struct Want {
    item: ItemId,
    look: Look,
    css: String,
    dark: bool,
}

struct Drawn {
    picture: Result<Arc<RenderImage>, &'static str>,
    look: Look,
    height: f32,
    used: Cell<u64>,
}

impl Drawn {
    fn bytes(&self) -> usize {
        self.picture.as_ref().map_or(0, |picture| {
            let size = picture.size(0);
            size.width.0.max(0) as usize * size.height.0.max(0) as usize * 4
        })
    }
}

/// The one visual that runs, over the whole window.
pub(super) struct FullScreen {
    chat: ThreadId,
    item: ItemId,
    title: SharedString,
    /// `None` until the page is read, and once it is stopped.
    page: Option<FullPage>,
    /// A link the page asked to open, waiting for the user.
    link: Option<String>,
    stopped: Option<&'static str>,
    focus: FocusHandle,
    before: Option<FocusHandle>,
    _run: Task<()>,
}

#[cfg(target_os = "macos")]
struct FullPage {
    view: Entity<gpui_webview::WebView>,
    _held: crate::browser_view::visual_page::Hardened,
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code, reason = "never built: only macOS draws pages")]
struct FullPage {
    view: Entity<gpui_webview::WebView>,
}

/// The theme's variables, as T3 Code names them.
fn root_css(cx: &App) -> String {
    let (theme, palette) = (cx.theme(), theme::palette(cx));
    let dark = theme.is_dark();
    let mut css = format!(
        ":root{{color-scheme:{};",
        if dark { "dark" } else { "light" }
    );
    let colors = [
        ("background", theme.background),
        ("foreground", theme.foreground),
        ("muted", theme.muted),
        ("muted-foreground", theme.muted_foreground),
        ("card", palette.surface),
        ("card-foreground", theme.foreground),
        ("popover", theme.popover),
        ("popover-foreground", theme.popover_foreground),
        ("secondary", theme.secondary),
        ("secondary-foreground", theme.secondary_foreground),
        ("border", theme.border),
        ("input", theme.input),
        ("ring", theme.ring),
        ("primary", theme.primary),
        ("primary-foreground", theme.primary_foreground),
        ("accent", palette.accent),
        ("accent-foreground", theme.accent_foreground),
        ("accent-surface", palette.accent_surface),
        ("accent-surface-foreground", theme.foreground),
        ("destructive", theme.danger),
        ("destructive-foreground", theme.danger_foreground),
        ("destructive-surface", theme.danger.opacity(0.13)),
        ("warning", palette.warning),
        ("warning-foreground", theme.foreground),
        ("warning-surface", palette.warning_surface),
        ("success", theme.success),
        ("success-foreground", theme.success_foreground),
        ("info", palette.info),
        ("info-foreground", theme.foreground),
        ("code-background", palette.inset),
        ("code-foreground", theme.foreground),
        ("chart-1", theme.chart_1),
        ("chart-2", theme.chart_2),
        ("chart-3", theme.chart_3),
        ("chart-4", theme.chart_4),
        ("chart-5", theme.chart_5),
        ("chart-6", palette.info),
    ];
    for (name, color) in colors {
        let color = gpui_kit::Rgba::from(color);
        let byte = |part: f32| (part.clamp(0., 1.) * 255.).round() as u8;
        css.push_str(&format!(
            "--{name}:#{:02x}{:02x}{:02x}{:02x};",
            byte(color.r),
            byte(color.g),
            byte(color.b),
            byte(color.a)
        ));
    }
    css.push_str(
        "--radius:0.625rem;\
         --font-sans:-apple-system,BlinkMacSystemFont,\"Segoe UI\",system-ui,sans-serif;\
         --font-mono:\"SF Mono\",\"SFMono-Regular\",Menlo,Consolas,monospace}",
    );
    css
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The page with the theme around it, read off the UI thread.
#[cfg(target_os = "macos")]
async fn document(
    engine: Engine,
    item: ItemId,
    css: String,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Result<String, &'static str> {
    cx.background_spawn(async move {
        let page = engine.html_render_page(&item).ok().flatten()?;
        Some(visual_document(&page, &css))
    })
    .await
    .ok_or("The page of this visual is missing.")
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use crate::browser_view::visual_page::{self, VisualMessage};
    use futures_lite::future::or;
    use gpui_webview::WebViewHandle;
    use std::rc::Rc;
    use tempa_engine::{HTML_RENDER_MAX_HEIGHT, PageEvent};

    /// A page that has not loaded, or does not answer, for this long is stopped.
    const LIMIT: Duration = Duration::from_secs(10);
    /// For the page to lay out again at its own height.
    const SETTLE: Duration = Duration::from_millis(250);
    const STOPPED: &str = "Stopped: the page did not finish. It may loop or use too much memory.";
    const FAILED: &str = "The visual could not be drawn.";

    fn owned(page: &Rc<wry::WebView>) -> &wry::WebView {
        page
    }

    async fn timeout<T>(
        time: Duration,
        work: impl Future<Output = T>,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Option<T> {
        let timer = cx.background_executor().timer(time);
        or(async { Some(work.await) }, async {
            timer.await;
            None
        })
        .await
    }

    /// Loads the page out of sight, at the chat's width, and takes its picture.
    pub(super) async fn picture(
        engine: Engine,
        item: ItemId,
        css: String,
        dark: bool,
        width: u32,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<(Arc<RenderImage>, f32), &'static str> {
        let document = document(engine, item, css, cx).await?;
        let (messages, heard) = async_channel::bounded(64);
        let bounds = |height: f64| wry::Rect {
            position: wry::dpi::LogicalPosition::new(-20_000., 0.).into(),
            size: wry::dpi::LogicalSize::new(f64::from(width), height).into(),
        };
        let (page, _held) = cx
            .update(|window, _| {
                let page = visual_page::builder(messages)
                    .with_bounds(bounds(600.))
                    .build_as_child(&*window)
                    .map_err(|error| {
                        log::warn!("building a visual's web view: {error}");
                        FAILED
                    })?;
                let page = Rc::new(page);
                let held = visual_page::harden(page.clone(), owned, dark, document)?;
                Ok::<_, &'static str>((page, held))
            })
            .map_err(|_| FAILED)??;
        let ready = async {
            loop {
                match heard.recv().await {
                    Ok(VisualMessage::Page(PageEvent::Ready(height))) => return Some(height),
                    Ok(VisualMessage::Crashed) | Err(_) => return None,
                    Ok(_) => {}
                }
            }
        };
        let height = timeout(LIMIT, ready, cx)
            .await
            .flatten()
            .ok_or(STOPPED)?
            .clamp(HTML_RENDER_MIN_HEIGHT, HTML_RENDER_MAX_HEIGHT);
        let _ = page.set_bounds(bounds(f64::from(height)));
        cx.background_executor().timer(SETTLE).await;
        let shot = visual_page::snapshot(&page, f64::from(width));
        let shot = timeout(LIMIT, shot.recv(), cx)
            .await
            .and_then(Result::ok)
            .flatten()
            .ok_or(STOPPED)?;
        let picture = cx
            .background_spawn(async move {
                // All of it, or only the unsendable field inside would move.
                let shot = shot;
                let tiff = shot.0.TIFFRepresentation()?.to_vec();
                let mut pixels =
                    image::load_from_memory_with_format(&tiff, image::ImageFormat::Tiff)
                        .ok()?
                        .into_rgba8();
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2); // GPUI RenderImage uses BGRA.
                }
                Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
            })
            .await
            .ok_or(FAILED)?;
        Ok((picture, height as f32))
    }

    /// Runs the page full screen until it is closed, asks for a link, or stops
    /// answering.
    pub(super) async fn run(
        workspace: gpui_kit::WeakEntity<Workspace>,
        engine: Engine,
        item: ItemId,
        css: String,
        dark: bool,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) {
        let stop = |why: &'static str, cx: &mut gpui_kit::AsyncWindowContext| {
            let _ = workspace.update(cx, |this, cx| {
                if let Some(full) = &mut this.visuals.full {
                    full.page = None;
                    full.stopped = Some(why);
                    cx.notify();
                }
            });
        };
        let document = match document(engine, item, css, cx).await {
            Ok(document) => document,
            Err(why) => return stop(why, cx),
        };
        let (messages, heard) = async_channel::bounded(64);
        let shown = workspace.update_in(cx, |this, window, cx| {
            let view = gpui_webview::WebView::build(visual_page::builder(messages), window, cx)
                .map_err(|error| {
                    log::warn!("building a visual's web view: {error}");
                    FAILED
                })?;
            let held = visual_page::harden(view.handle(), WebViewHandle::raw, dark, document)?;
            let view = cx.new(|_| view);
            if let Some(full) = &mut this.visuals.full {
                full.page = Some(FullPage { view, _held: held });
                cx.notify();
            }
            Ok::<_, &'static str>(())
        });
        match shown {
            Ok(Ok(())) => {}
            Ok(Err(why)) => return stop(why, cx),
            Err(_) => return,
        }
        let mut waited = Duration::ZERO;
        loop {
            let tick = Duration::from_secs(2);
            match timeout(tick, heard.recv(), cx).await {
                Some(Ok(VisualMessage::Page(PageEvent::Link(url)))) => {
                    let _ = workspace.update(cx, |this, cx| {
                        if let Some(full) = &mut this.visuals.full {
                            full.link = Some(url);
                            cx.notify();
                        }
                    });
                }
                Some(Ok(VisualMessage::Page(PageEvent::Escape))) => {
                    let _ = workspace
                        .update_in(cx, |this, window, cx| this.close_full_visual(window, cx));
                    return;
                }
                Some(Ok(VisualMessage::Crashed) | Err(_)) => return stop(STOPPED, cx),
                Some(Ok(_)) => {}
                None => {
                    let Ok(Some(answer)) = workspace.update(cx, |this, cx| {
                        let page = this.visuals.full.as_ref()?.page.as_ref()?;
                        Some(visual_page::ping(page.view.read(cx).raw()))
                    }) else {
                        return;
                    };
                    match timeout(tick, answer.recv(), cx).await {
                        Some(_) => waited = Duration::ZERO,
                        None => waited += tick,
                    }
                    if waited >= LIMIT {
                        return stop(STOPPED, cx);
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    use super::*;

    const ONLY_MACOS: &str = "Visuals are drawn on macOS only for now.";

    pub(super) async fn picture(
        _: Engine,
        _: ItemId,
        _: String,
        _: bool,
        _: u32,
        _: &mut gpui_kit::AsyncWindowContext,
    ) -> Result<(Arc<RenderImage>, f32), &'static str> {
        Err(ONLY_MACOS)
    }

    pub(super) async fn run(
        workspace: gpui_kit::WeakEntity<Workspace>,
        _: Engine,
        _: ItemId,
        _: String,
        _: bool,
        cx: &mut gpui_kit::AsyncWindowContext,
    ) {
        let _ = workspace.update(cx, |this, cx| {
            if let Some(full) = &mut this.visuals.full {
                full.stopped = Some(ONLY_MACOS);
                cx.notify();
            }
        });
    }
}

impl Workspace {
    /// A published page in its reply's place: its picture, or its text while
    /// there is none.
    pub(super) fn render_visual(
        &self,
        open: &OpenThread,
        item: &Item,
        visual: HtmlRender,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let id = |prefix: &str| SharedString::from(format!("{prefix}-{}", item.id));
        let css = root_css(cx);
        let (theme_hash, dark) = (hash(&css), cx.theme().is_dark());
        let drawn = self.visuals.drawn.get(&item.id);
        if let Some(drawn) = drawn {
            drawn.used.set(self.visuals.clock.get() + 1);
            self.visuals.clock.set(drawn.used.get());
        }
        let height = drawn.map_or(visual.height as f32, |drawn| drawn.height);
        let body = match drawn.map(|drawn| (&drawn.picture, drawn.look.width)) {
            Some((Ok(picture), width)) => img(picture.clone())
                .flex_none()
                .w(px(width as f32))
                .h(px(height))
                .into_any_element(),
            Some((Err(why), _)) => v_flex()
                .id(id("visual-problem"))
                .size_full()
                .gap_1()
                .p_2()
                .overflow_hidden()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(SharedString::from(*why))
                .child(SharedString::from(item.text.clone()))
                .into_any_element(),
            None => div()
                .p_2()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(format!("Drawing {}…", visual.title))
                .into_any_element(),
        };
        let seen = drawn.map(|drawn| drawn.look);
        let this = cx.weak_entity();
        let wanted = item.id.clone();
        // Asks for a picture once the column's width is known.
        let measure = canvas(
            move |bounds, window, cx| {
                let width = f32::from(bounds.size.width).round().max(0.) as u32;
                let look = Look {
                    width,
                    theme: theme_hash,
                };
                if width == 0 || seen == Some(look) {
                    return;
                }
                let want = Want {
                    item: wanted,
                    look,
                    css,
                    dark,
                };
                window.defer(cx, move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.want_visual(want, window, cx));
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let group = id("visual");
        let action = |prefix: &str, icon: IconName, label: &'static str| {
            Button::new(id(prefix))
                .outline()
                .xsmall()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
        };
        let (full, browser, copy) = (item.id.clone(), item.id.clone(), item.id.clone());
        let chat = open.thread.id.clone();
        let title = SharedString::from(visual.title.clone());
        div()
            .id(group.clone())
            .test_support()
            .group(group.clone())
            .relative()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .rounded(cx.theme().radius)
            .aria_label(title.clone())
            .cursor_pointer()
            .on_click(cx.listener({
                let (chat, title, item) = (chat.clone(), title.clone(), item.id.clone());
                move |this, _, window, cx| {
                    this.open_full_visual(chat.clone(), item.clone(), title.clone(), window, cx)
                }
            }))
            .child(body)
            .child(measure)
            .child(
                h_flex()
                    .absolute()
                    .top_1()
                    .right_1()
                    .gap_1()
                    .invisible()
                    .group_hover(group, |actions| actions.visible())
                    .child(
                        action("visual-full", IconName::Maximize2, "Full screen").on_click(
                            cx.listener({
                                let title = title.clone();
                                move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    let (chat, item) = (chat.clone(), full.clone());
                                    this.open_full_visual(chat, item, title.clone(), window, cx)
                                }
                            }),
                        ),
                    )
                    .child(
                        action("visual-browser", IconName::ExternalLink, "Open in browser")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_visual_in_browser(browser.clone(), title.clone(), cx)
                            })),
                    )
                    .child(
                        action("visual-copy", IconName::Copy, "Copy").on_click(cx.listener(
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.copy_visual(copy.clone(), cx)
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    fn want_visual(&mut self, want: Want, window: &mut Window, cx: &mut Context<Self>) {
        let visuals = &mut self.visuals;
        if visuals
            .drawing
            .as_ref()
            .is_some_and(|(item, look, _)| *item == want.item && *look == want.look)
        {
            return;
        }
        visuals.waiting.retain(|waiting| waiting.item != want.item);
        visuals.waiting.push(want);
        if visuals.waiting.len() > WAITING {
            visuals.waiting.remove(0);
        }
        self.draw_next_visual(window, cx);
    }

    fn draw_next_visual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visuals.drawing.is_some() {
            return;
        }
        // The last asked for is the one on screen.
        let Some(want) = self.visuals.waiting.pop() else {
            return;
        };
        let engine = self.engine.clone();
        let (item, look) = (want.item.clone(), want.look);
        let task = cx.spawn_in(window, async move |this, cx| {
            let picture = native::picture(
                engine,
                want.item.clone(),
                want.css,
                want.dark,
                look.width,
                cx,
            )
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.visual_drawn(want.item, look, picture, window, cx)
            });
        });
        self.visuals.drawing = Some((item, look, task));
    }

    fn visual_drawn(
        &mut self,
        item: ItemId,
        look: Look,
        picture: Result<(Arc<RenderImage>, f32), &'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.visuals.drawing = None;
        let index = self
            .open
            .as_ref()
            .and_then(|open| open.items.iter().position(|other| other.id == item));
        let fallback = index
            .and_then(|ix| html_render_of(&self.open.as_ref()?.items[ix]))
            .map_or(HTML_RENDER_MIN_HEIGHT, |visual| visual.height);
        let (picture, height) = match picture {
            Ok((picture, height)) => (Ok(picture), height),
            Err(why) => (Err(why), fallback as f32),
        };
        self.visuals.clock.set(self.visuals.clock.get() + 1);
        let drawn = Drawn {
            picture,
            look,
            height,
            used: self.visuals.clock.clone(),
        };
        let mut dropped: Vec<Drawn> = self
            .visuals
            .drawn
            .insert(item.clone(), drawn)
            .into_iter()
            .collect();
        let mut held: usize = self.visuals.drawn.values().map(Drawn::bytes).sum();
        while held > PICTURE_BYTES {
            let Some(oldest) = self
                .visuals
                .drawn
                .iter()
                .filter(|(other, _)| **other != item)
                .min_by_key(|(_, drawn)| drawn.used.get())
                .map(|(other, _)| other.clone())
            else {
                break;
            };
            if let Some(drawn) = self.visuals.drawn.remove(&oldest) {
                held -= drawn.bytes();
                dropped.push(drawn);
            }
        }
        for drawn in dropped {
            if let Ok(picture) = drawn.picture {
                cx.drop_image(picture, Some(window));
            }
        }
        if let (Some(ix), Some(open)) = (index, &mut self.open) {
            open.transcript.changed(ix);
        }
        cx.notify();
        self.draw_next_visual(window, cx);
    }

    fn open_full_visual(
        &mut self,
        chat: ThreadId,
        item: ItemId,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (css, dark) = (root_css(cx), cx.theme().is_dark());
        let engine = self.engine.clone();
        let before = window.focused(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let run = cx.spawn_in(window, {
            let item = item.clone();
            async move |this, cx| native::run(this, engine, item, css, dark, cx).await
        });
        self.visuals.full = Some(FullScreen {
            chat,
            item,
            title,
            page: None,
            link: None,
            stopped: None,
            focus,
            before,
            _run: run,
        });
        cx.notify();
    }

    pub(super) fn close_full_visual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(full) = self.visuals.full.take() else {
            return;
        };
        if let Some(page) = &full.page {
            page.view.update(cx, |view, _| view.hide());
        }
        if let Some(before) = full.before {
            before.focus(window, cx);
        }
        cx.notify();
    }

    /// Full screen ends with anything that would have to show above the page.
    pub(super) fn settle_visuals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(full) = &self.visuals.full else {
            return;
        };
        let elsewhere = self.panel != Panel::Chat
            || self.palette.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
            || self
                .open
                .as_ref()
                .is_none_or(|open| open.thread.id != full.chat);
        if elsewhere {
            self.close_full_visual(window, cx);
        }
    }

    pub(super) fn render_full_visual(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let full = self.visuals.full.as_ref()?;
        let palette = theme::palette(cx);
        let (item, title) = (full.item.clone(), full.title.clone());
        let header = h_flex()
            .gap_2()
            .px_3()
            .py_2()
            // Clear of the window's own buttons.
            .when(cfg!(target_os = "macos"), |header| header.pl(px(84.)))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(full.title.clone()),
            )
            .when_some(full.link.clone(), |header, url| {
                let shown: String = url.chars().take(80).collect();
                header
                    .child(
                        div()
                            .id("visual-link")
                            .test_support()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.text_secondary)
                            .child(format!("Open {shown}?")),
                    )
                    .child(
                        Button::new("visual-link-open")
                            .primary()
                            .xsmall()
                            .label("Open link")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(why) = crate::links::open_url(&url, cx) {
                                    this.notice = Some(why.into());
                                }
                                if let Some(full) = &mut this.visuals.full {
                                    full.link = None;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("visual-link-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(full) = &mut this.visuals.full {
                                    full.link = None;
                                }
                                cx.notify();
                            })),
                    )
            })
            .child(
                Button::new("visual-full-browser")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .accessibility_label("Open in browser")
                    .tooltip("Open in browser")
                    .on_click(cx.listener({
                        let item = item.clone();
                        move |this, _, _, cx| {
                            this.open_visual_in_browser(item.clone(), title.clone(), cx)
                        }
                    })),
            )
            .child(
                Button::new("visual-full-copy")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Copy)
                    .accessibility_label("Copy")
                    .tooltip("Copy")
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.copy_visual(item.clone(), cx)),
                    ),
            )
            .child(
                Button::new("visual-full-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .accessibility_label("Exit full screen")
                    .tooltip("Exit full screen (Esc)")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.close_full_visual(window, cx)),
                    ),
            );
        let body = match (&full.page, full.stopped) {
            (Some(page), _) => div().size_full().child(page.view.clone()),
            (None, why) => div()
                .p_4()
                .text_sm()
                .text_color(palette.text_secondary)
                .child(why.unwrap_or("Loading…")),
        };
        Some(
            v_flex()
                .id("visual-fullscreen")
                .test_support()
                .track_focus(&full.focus)
                .on_key_down(
                    cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.close_full_visual(window, cx);
                        }
                    }),
                )
                .absolute()
                .inset_0()
                .occlude()
                .bg(cx.theme().background)
                .child(header)
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .justify_center()
                        .child(div().h_full().w_full().max_w(px(1176.)).child(body)),
                )
                .into_any_element(),
        )
    }

    /// Writes the page to a file of the user's own and hands it to the system.
    fn open_visual_in_browser(
        &mut self,
        item: ItemId,
        title: SharedString,
        cx: &mut Context<Self>,
    ) {
        let (engine, css) = (self.engine.clone(), root_css(cx));
        cx.spawn(async move |this, cx| {
            let file = cx
                .background_spawn(async move {
                    let page = engine
                        .html_render_page(&item)
                        .map_err(|error| error.to_string())?
                        .ok_or("the page is missing")?;
                    let copy =
                        tempa_engine::browser_document(&title, &visual_document(&page, &css));
                    write_private(&item, &copy).map_err(|error| error.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| match file {
                Ok(file) => cx.open_with_system(&file),
                Err(error) => {
                    this.fail("Could not open the visual", error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_visual(&mut self, item: ItemId, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let page = cx
                .background_spawn(async move { engine.html_render_page(&item) })
                .await;
            let _ = this.update(cx, |this, cx| match page {
                Ok(Some(page)) => cx.write_to_clipboard(ClipboardItem::new_string(page)),
                Ok(None) => this.fail("Could not copy the visual", "the page is missing"),
                Err(error) => this.fail("Could not copy the visual", error),
            });
        })
        .detach();
    }
}

/// A file only this user reads, made anew so nothing already there is written
/// through.
fn write_private(item: &ItemId, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let folder = std::env::temp_dir().join("tempa-visuals");
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{item}.html"));
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(text.as_bytes())?;
    Ok(path)
}

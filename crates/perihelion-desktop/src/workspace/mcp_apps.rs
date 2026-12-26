//! The window's side of an MCP app: its messages go to the engine, its page
//! gets the answers, and what needs the user's word is asked above it.
//!
//! In the chat an app is a still picture, like any visual, so there it only
//! loads its data. Full screen it runs.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{h_flex, v_flex};
use perihelion_engine::{McpApp, McpAppRequest, McpAppStep, mcp_app_of};
use std::sync::atomic::{AtomicU64, Ordering};

/// The scripts that post `messages` to the app in its page.
pub(super) fn scripts(messages: &[serde_json::Value]) -> impl Iterator<Item = String> {
    messages
        .iter()
        .map(|message| format!("window.perihelion?.({message})"))
}

/// Reads a message as the app sent it, off the UI thread: it can be large.
pub(super) async fn read(
    engine: &Engine,
    item: &ItemId,
    app: &McpApp,
    message: String,
    dark: bool,
    full: bool,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Option<McpAppStep> {
    let (engine, item, app) = (engine.clone(), item.clone(), app.clone());
    cx.background_spawn(async move {
        let message: serde_json::Value = serde_json::from_str(&message).ok()?;
        Some(engine.mcp_app_hear(&item, &app, &message["message"], dark, full))
    })
    .await
}

/// A request waiting for the user, and since when.
pub(super) struct AppAsk {
    question: SharedString,
    request: McpAppRequest,
    asked: std::time::Instant,
    scroll: gpui_kit::ScrollHandle,
}

impl Workspace {
    pub(super) fn app_of(&self, item: &ItemId) -> Option<McpApp> {
        let items = &self.open.as_ref()?.items;
        items.iter().find(|i| i.id == *item).and_then(mcp_app_of)
    }

    fn post_to_app(&self, item: &ItemId, message: serde_json::Value, cx: &App) {
        let Some(full) = self.visuals.full.as_ref().filter(|f| f.item == *item) else {
            return;
        };
        let Some(page) = &full.page else { return };
        for script in scripts(&[message]) {
            if let Err(error) = page.view.read(cx).raw().evaluate_script(&script) {
                log::warn!("answering an app: {error}");
            }
        }
    }

    /// What a message of the app running full screen came to.
    pub(super) fn apply_app_step(
        &mut self,
        item: &ItemId,
        step: McpAppStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match step {
            McpAppStep::Nothing | McpAppStep::Height(_) => {}
            McpAppStep::Send(messages) => {
                for message in messages {
                    self.post_to_app(item, message, cx);
                }
            }
            McpAppStep::Run(request) => self.run_app_request(item.clone(), request, window, cx),
            McpAppStep::Ask(question, request) => {
                let now = cx.background_executor().now();
                match &mut self.visuals.full {
                    // One question at a time, so the app cannot swap it.
                    Some(full) if full.ask.is_none() && full.item == *item => {
                        full.ask = Some(AppAsk {
                            question: question.into(),
                            request,
                            asked: now,
                            scroll: gpui_kit::ScrollHandle::new(),
                        });
                        cx.notify();
                    }
                    _ => self.post_to_app(item, request.declined(), cx),
                }
            }
            McpAppStep::Close => self.close_full_visual(window, cx),
        }
    }

    /// Runs it for the app full screen, which ends the wait when it closes.
    fn run_app_request(
        &mut self,
        item: ItemId,
        request: McpAppRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        static NUMBERS: AtomicU64 = AtomicU64::new(0);
        let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
        let call = self.engine.mcp_app_start(&item, request);
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = call.done.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(full) = &mut this.visuals.full {
                    full.calls.remove(&number);
                }
                if let Some(address) = done.open
                    && let Err(why) = crate::links::open_url(&address, cx)
                {
                    this.notice = Some(why.into());
                    cx.notify();
                }
                this.post_to_app(&item, done.reply, cx);
                if let Some(text) = done.message {
                    this.send_app_message(text, window, cx);
                }
            });
        });
        if let Some(full) = &mut self.visuals.full {
            full.calls.insert(number, task);
        }
    }

    /// The user allowed it: sent now, or after the running turn.
    fn send_app_message(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        self.queue.push(open.thread.id.clone(), text);
        self.dispatch_queued(window, cx);
        cx.notify();
    }

    fn answer_app(&mut self, allow: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(full) = &mut self.visuals.full else {
            return;
        };
        // A click meant for the page is no answer.
        let read = |ask: &AppAsk| cx.background_executor().now() - ask.asked >= visuals::UNREAD;
        if allow && !full.ask.as_ref().is_some_and(read) {
            return;
        }
        let Some(ask) = full.ask.take() else { return };
        let item = full.item.clone();
        if allow {
            self.run_app_request(item, ask.request, window, cx);
        } else {
            self.post_to_app(&item, ask.request.declined(), cx);
        }
        cx.notify();
    }

    pub(super) fn render_app_ask(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ask = self.visuals.full.as_ref()?.ask.as_ref()?;
        // The app chooses the order, so what matters can stand below the fold.
        let more = ask.question.lines().count() > 8 || ask.question.len() > 600;
        Some(
            h_flex()
                .id("visual-app-ask")
                .test_support()
                .w_full()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .relative()
                                .child(
                                    div()
                                        .id("visual-app-question")
                                        .max_h(px(240.))
                                        .overflow_y_scroll()
                                        .track_scroll(&ask.scroll)
                                        .child(ask.question.clone()),
                                )
                                .child(Scrollbar::vertical(&ask.scroll)),
                        )
                        .when(more, |it| {
                            it.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Scroll to read all of it before you allow it."),
                            )
                        }),
                )
                .child(
                    Button::new("visual-app-allow")
                        .primary()
                        .xsmall()
                        .label("Allow")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.answer_app(true, window, cx)),
                        ),
                )
                .child(
                    Button::new("visual-app-cancel")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.answer_app(false, window, cx)),
                        ),
                )
                .into_any_element(),
        )
    }
}

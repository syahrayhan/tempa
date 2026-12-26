//! The window's side of an MCP app: its messages go to the engine, its page
//! gets the answers, and what needs the user's word is asked above it.
//!
//! In the chat an app is a still picture, like any visual, so there it only
//! loads its data. Full screen it runs.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::h_flex;
use perihelion_engine::{McpApp, McpAppRequest, McpAppStep, mcp_app_of};

/// The scripts that post `messages` to the app in its page.
pub(super) fn scripts(messages: &[serde_json::Value]) -> impl Iterator<Item = String> {
    messages
        .iter()
        .map(|message| format!("window.perihelion?.({message})"))
}

/// A request waiting for the user, and since when.
pub(super) struct AppAsk {
    question: SharedString,
    request: McpAppRequest,
    asked: std::time::Instant,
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

    /// A message of the app running full screen.
    pub(super) fn hear_app(
        &mut self,
        item: &ItemId,
        message: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(app) = self.app_of(item) else { return };
        let dark = cx.theme().is_dark();
        match self.engine.mcp_app_hear(item, &app, &message, dark, true) {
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
                        });
                        cx.notify();
                    }
                    _ => self.post_to_app(item, request.declined(), cx),
                }
            }
            McpAppStep::Close => self.close_full_visual(window, cx),
        }
    }

    fn run_app_request(
        &mut self,
        item: ItemId,
        request: McpAppRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = item.clone();
            let done = cx
                .background_spawn(async move { engine.mcp_app_run(&id, &request) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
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
        })
        .detach();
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
                    div()
                        .id("visual-app-question")
                        .flex_1()
                        .min_w_0()
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .child(ask.question.clone()),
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

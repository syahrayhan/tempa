//! Split view: a second chat shown beside the open one, so two agents can be
//! watched side by side. The second pane follows its chat live but is for
//! reading; "Focus" swaps the two chats so the composer talks to the other one.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::relative;

/// The chat shown in the right half of the split.
pub(super) struct SplitPane {
    pub(super) thread: Thread,
    project_name: String,
    pub(super) items: Vec<Item>,
    scroll: ScrollHandle,
}

impl SplitPane {
    /// A pane on `view`, at its end.
    pub(super) fn new(view: perihelion_engine::ThreadView) -> Self {
        let scroll = ScrollHandle::new();
        scroll.scroll_to_bottom();
        Self {
            thread: view.thread,
            project_name: view.project.name,
            items: view.items,
            scroll,
        }
    }

    pub(super) fn scroll_to_bottom(&self) {
        self.scroll.scroll_to_bottom();
    }
}

impl Workspace {
    /// Shows `thread_id` beside the open chat.
    pub(super) fn open_split(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id)
        {
            self.notice =
                Some("That chat is already open. Pick another chat to show beside it.".into());
            cx.notify();
            return;
        }
        let view = match self.engine.thread_view(thread_id) {
            Ok(view) => view,
            Err(error) => {
                self.fail("Couldn't open the chat in split view", error);
                cx.notify();
                return;
            }
        };
        self.split = Some(SplitPane::new(view));
        self.unseen.remove(thread_id);
        self.panel = Panel::Chat;
        cx.notify();
    }

    pub(super) fn close_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.split.take().is_some() {
            self.focus_content(window, cx);
            cx.notify();
        }
    }

    /// Swaps the two chats: the split one becomes the open chat with the
    /// composer, and the chat that was open moves to the split pane.
    pub(super) fn focus_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(split) = &self.split else { return };
        let other = split.thread.id.clone();
        let current = self.open.as_ref().map(|open| open.thread.id.clone());
        self.open_thread(&other, window, cx);
        if let Some(current) = current {
            self.open_split(&current, cx);
        }
    }

    /// Drops the split pane when its chat goes away.
    pub(super) fn drop_split(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        if self
            .split
            .as_ref()
            .is_some_and(|split| gone(&split.thread.id))
        {
            self.split = None;
        }
    }

    /// Re-reads the split chat from the store, after its turn ends.
    pub(super) fn reload_split(&mut self) {
        let Some(split) = &mut self.split else { return };
        if let Ok(view) = self.engine.thread_view(&split.thread.id) {
            split.thread = view.thread;
            split.items = view.items;
            split.scroll.scroll_to_bottom();
        }
    }

    /// Whether an agent is working on `thread_id` right now, and whether it
    /// waits for a permission answer.
    pub(super) fn split_state(&self, thread_id: &ThreadId) -> (bool, bool) {
        let live = self
            .live
            .values()
            .find(|live| live.thread_id == *thread_id && live.recorder.is_some());
        (
            live.is_some(),
            live.is_some_and(|live| live.permission().is_some())
                || self.question_card_of(thread_id).is_some(),
        )
    }

    /// The transcript of a chat that is followed, not typed into.
    pub(super) fn pane_body(
        &self,
        split: &SplitPane,
        items: &[Item],
        running: bool,
        popped: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if items.is_empty() {
            v_flex()
                .flex_1()
                .p_4()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Nothing in this chat yet.")
                .into_any_element()
        } else {
            let hidden = perihelion_engine::hidden_items(items, self.settings.tool_calls, running);
            let shown = items.iter().zip(hidden).filter(|(_, hidden)| !hidden);
            let rows = shown.filter_map(|(item, _)| {
                split_row(item, running, self.settings.streaming_mode, popped, cx)
            });
            div()
                .id("split-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&split.scroll)
                .child(v_flex().w_full().min_w_0().p_4().gap_3().children(rows))
                .into_any_element()
        }
    }

    pub(super) fn render_split(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let split = self.split.as_ref()?;
        let palette = theme::palette(cx);
        let (running, waiting) = self.split_state(&split.thread.id);
        let status: AnyElement = if waiting {
            div()
                .flex_none()
                .text_xs()
                .text_color(palette.warning)
                .child("Needs your answer")
                .into_any_element()
        } else if running {
            h_flex()
                .flex_none()
                .gap_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(Spinner::new().xsmall())
                .child("Working")
                .into_any_element()
        } else {
            div().into_any_element()
        };

        let header = h_flex()
            .flex_none()
            .min_w_0()
            .h(theme::layout::subbar_h())
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Icon::new(IconName::Columns2)
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().child(split.thread.title.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(palette.text_faint)
                            .child(split.project_name.clone()),
                    ),
            )
            .child(status)
            .child(
                Button::new("split-focus")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::ArrowLeftRight)
                    .label("Focus")
                    .tooltip("Swap the chats so you can type to this one")
                    .on_click(cx.listener(|this, _, window, cx| this.focus_split(window, cx))),
            )
            .child(
                Button::new("split-close")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::X)
                    .accessibility_label("Close split view")
                    .tooltip("Close split view")
                    .on_click(cx.listener(|this, _, window, cx| this.close_split(window, cx))),
            );

        let body = self.pane_body(split, &split.items, running, false, cx);

        Some(
            v_flex()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .border_l_1()
                .border_color(cx.theme().border)
                .child(header)
                .child(body)
                .children(self.pane_question(&split.thread.id))
                .into_any_element(),
        )
    }
}

/// The follow window has no panels of its own, so a web link leaves it and any
/// other link does nothing there.
fn linked(text: TextView, popped: bool, cx: &mut Context<Workspace>) -> TextView {
    if popped {
        text.on_link_click(|url, _, _, cx| {
            if incoming::is_web_page(url) {
                cx.open_url(url);
            }
        })
    } else {
        text.on_link_click(Workspace::link_click(cx))
    }
}

/// One item of the split chat, drawn compactly; `None` for items the pane skips.
fn split_row(
    item: &Item,
    running: bool,
    streaming: StreamingMode,
    popped: bool,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    let palette = theme::palette(cx);
    let id = |prefix: &str| SharedString::from(format!("split-{prefix}-{}", item.id));
    let row = match item.kind {
        ItemKind::UserMessage => {
            let (prompt, comments) = crate::review_comment::split_comments(&item.text);
            let (prompt, references) = references::split_references(prompt);
            h_flex()
                .w_full()
                .justify_end()
                .child(
                    div()
                        .max_w(relative(0.85))
                        .min_w_0()
                        .px_3()
                        .py_2()
                        .rounded(px(12.))
                        .bg(palette.accent_surface)
                        .text_sm()
                        .when(!references.is_empty(), |this| {
                            let key = format!("split-{}", item.id);
                            this.child(
                                Workspace::sent_references(&key, &references, cx)
                                    .when(!prompt.is_empty(), |chips| chips.mb_1p5()),
                            )
                        })
                        .when(!prompt.is_empty(), |this| this.child(prompt.to_owned()))
                        .children(review_comments::sent_comments(&item.id, comments, cx)),
                )
                .into_any_element()
        }
        // Plain text: a page's words are not Markdown, and carry no links.
        ItemKind::AssistantMessage if perihelion_engine::html_render_of(item).is_some() => div()
            .id(id("visual"))
            .test_support()
            .w_full()
            .min_w_0()
            .text_sm()
            .child(item.text.clone())
            .into_any_element(),
        ItemKind::AssistantMessage => {
            let text = if running && item.status == ItemStatus::InProgress {
                streamed_text(streaming, &item.text)
            } else {
                &item.text
            };
            if text.is_empty() {
                return None;
            }
            div()
                .w_full()
                .min_w_0()
                .text_sm()
                .child(linked(
                    inline_media::reply_style(
                        TextView::markdown(
                            id("message"),
                            crate::math::shown(text, cx).into_owned(),
                        ),
                        cx,
                    ),
                    popped,
                    cx,
                ))
                .into_any_element()
        }
        ItemKind::HandoffMarker if perihelion_engine::is_new_session(item) => {
            fresh_session::divider(cx)
        }
        ItemKind::Reasoning | ItemKind::HandoffMarker => return None,
        ItemKind::Error => div()
            .w_full()
            .text_xs()
            .text_color(cx.theme().danger)
            .child(item.text.lines().next().unwrap_or_default().to_owned())
            .into_any_element(),
        _ => {
            let title = item.text.lines().next().unwrap_or_default().to_owned();
            let failed = item.status == ItemStatus::Failed;
            h_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .text_xs()
                .text_color(if failed {
                    cx.theme().danger
                } else {
                    palette.text_secondary
                })
                .when(item.status == ItemStatus::InProgress, |this| {
                    this.child(Spinner::new().xsmall())
                })
                .child(div().flex_1().min_w_0().truncate().child(title))
                .into_any_element()
        }
    };
    Some(row)
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};
    use perihelion_core::{Item, ItemId, ItemKind, ItemStatus};

    /// Its words are shown in their own plain element, never the Markdown one.
    #[gpui_kit::test]
    fn a_published_page_is_plain_text_beside_the_chat(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let id = ItemId::generate();
        let item = Item {
            id: id.clone(),
            thread_id: ids[1].clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "Visual: Chart\n[click](https://example.com)".into(),
            detail: Some(serde_json::json!({"html_render": {"title": "Chart", "height": 200}})),
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 1,
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_split(&ids[1], cx);
                view.split.as_mut().unwrap().items.push(item);
                cx.notify();
            });
            window.render_frame(app);
            assert!(
                window
                    .try_find(gpui_kit::SharedString::from(format!("split-visual-{id}")))
                    .is_some()
            );
        })
        .unwrap();
    }
}

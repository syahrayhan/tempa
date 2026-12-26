//! What the window does for an agent's own subagents.

use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::{ItemChange, SUBAGENT_DETAIL, SUBAGENT_REPORT};

use super::*;

/// The chat of the subagent a row of its parent's history stands for.
pub(super) fn subagent_of(item: &Item) -> Option<ThreadId> {
    let id = item.detail.as_ref()?.get(SUBAGENT_DETAIL)?.as_str()?;
    Some(ThreadId(id.to_owned()))
}

impl Workspace {
    /// Shows what `event` changed about subagents: the items their own chats
    /// gained, wherever such a chat is on screen, and how many run.
    pub(super) fn show_subagents(&mut self, event: &AgentEvent, changes: Vec<ItemChange>) {
        for change in changes {
            let item = change.item;
            for split in self.panes_of(&item.thread_id) {
                upsert(&mut split.items, item.clone());
                split.scroll_to_bottom();
            }
            if let Some(open) = &mut self.open
                && open.thread.id == item.thread_id
            {
                let ix = upsert(&mut open.items, item);
                open.transcript.changed(ix);
            }
        }
        if matches!(event, AgentEvent::Subagent { .. }) {
            self.native_subagents = self.engine.running_subagents().unwrap_or_default();
        }
    }

    /// Whether the chat on screen is a subagent's, which takes no message.
    pub(super) fn viewing_subagent(&self, open: &OpenThread) -> bool {
        self.open_subagent
            .as_ref()
            .is_some_and(|subagent| subagent.thread_id == open.thread.id)
    }

    /// What stands where the composer would in a subagent's chat.
    pub(super) fn render_subagent_bar(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.viewing_subagent(open) {
            return None;
        }
        let parent = open.thread.parent_thread_id.clone()?;
        let model = self.open_subagent.as_ref().and_then(|s| s.model.clone());
        let palette = theme::palette(cx);
        Some(
            h_flex()
                .id("subagent-read-only")
                .test_support()
                .w_full()
                .gap_3()
                .justify_between()
                .text_sm()
                .text_color(palette.text_secondary)
                .child(
                    v_flex()
                        .min_w_0()
                        .child("This subagent is read-only. Message the parent thread instead.")
                        .children(model.map(|model| div().text_xs().child(model))),
                )
                .child(
                    Button::new("subagent-parent")
                        .outline()
                        .small()
                        .icon(IconName::ArrowLeft)
                        .label("Back to parent")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_thread(&parent, window, cx)
                        })),
                )
                .into_any_element(),
        )
    }

    /// A subagent's row in its parent's history: what it is, how it went and
    /// what it reported. A click opens its chat.
    pub(super) fn render_subagent_row(
        &self,
        item: &Item,
        child: ThreadId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let title = item.text.clone();
        let state = match item.status {
            ItemStatus::InProgress => "Running",
            ItemStatus::Failed => "Failed",
            _ => "Done",
        };
        let report = item
            .detail
            .as_ref()
            .and_then(|detail| detail.get(SUBAGENT_REPORT))
            .and_then(|report| report.as_str())
            .and_then(|report| report.lines().find(|line| !line.trim().is_empty()))
            .map(str::to_owned);
        h_flex()
            .id(SharedString::from(format!("subagent-{}", item.id)))
            .test_support()
            .aria_label(format!("{title}, {state}. Open"))
            .role(gpui_kit::Role::Button)
            .tab_index(0)
            .w_full()
            .min_w_0()
            .gap_2()
            .cursor_pointer()
            .text_sm()
            .text_color(palette.text_secondary)
            .child(Icon::new(IconName::Bot).small())
            .child(div().flex_none().max_w_1_2().truncate().child(title))
            .child(div().flex_none().text_xs().child(state))
            .children(report.map(|report| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(cx.theme().muted_foreground)
                    .child(report)
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.open_thread(&child, window, cx)))
            .into_any_element()
    }
}

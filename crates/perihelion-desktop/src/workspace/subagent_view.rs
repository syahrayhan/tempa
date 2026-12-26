//! What the window does for an agent's own subagents.

use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::{ItemChange, SUBAGENT_DETAIL, SUBAGENT_REPORT};

use super::*;

/// The chat of the subagent a row of its parent's history stands for.
pub(super) fn subagent_of(item: &Item) -> Option<ThreadId> {
    let id = item.detail.as_ref()?.get(SUBAGENT_DETAIL)?.as_str()?;
    Some(ThreadId(id.to_owned()))
}

impl OpenThread {
    /// The worktree shown for the chat. A subagent has none of its own and
    /// works in its parent's, which `workspace` names.
    pub(super) fn worktree(&self) -> Option<&str> {
        self.thread
            .worktree_path
            .as_deref()
            .or(match &self.workspace {
                WorkspaceChoice::Existing { path, .. } => Some(path),
                _ => None,
            })
    }

    /// The branch of [`Self::worktree`], or of the chat itself.
    pub(super) fn branch(&self) -> Option<&str> {
        self.thread.branch.as_deref().or(match &self.workspace {
            WorkspaceChoice::Existing { branch, .. } => branch.as_deref(),
            _ => None,
        })
    }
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
            self.refresh_subagent_list();
        }
    }

    /// Opens a subagent or helper chat where Settings says, or with `other`
    /// (Cmd or Ctrl click, middle click) in the other place.
    pub(super) fn open_helper(
        &mut self,
        id: &ThreadId,
        other: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.open_side_threads_in_main != other {
            self.open_thread(id, window, cx);
            return;
        }
        let Some(tabs) = self.tabs_mut() else { return };
        let surface = tabs.thread_tab(id);
        self.open_surface(surface, window, cx);
    }

    /// The chat of the tab `slot`, if it is one of the open chat's.
    fn tab_thread(&self, slot: u32) -> Option<&ThreadId> {
        let open = self.open.as_ref()?;
        self.right.tabs.get(&open.thread.id)?.threads.get(&slot)
    }

    pub(super) fn ensure_thread_tab(&mut self, slot: u32) {
        let Some(id) = self.tab_thread(slot).cloned() else {
            return;
        };
        if !self.tab_panes.contains_key(&id)
            && let Ok(view) = self.engine.thread_view(&id)
        {
            self.tab_panes.insert(id, split::SplitPane::new(view));
        }
    }

    pub(super) fn reload_thread_tabs(&mut self) {
        // What has no tab any more is not read again; a new tab reads it anew.
        let tabs = &self.right.tabs;
        self.tab_panes.retain(|id, _| {
            tabs.values()
                .any(|entry| entry.threads.values().any(|shown| shown == id))
        });
        for (id, pane) in &mut self.tab_panes {
            if let Ok(view) = self.engine.thread_view(id) {
                pane.thread = view.thread;
                pane.items = view.items;
                pane.scroll_to_bottom();
            }
        }
    }

    pub(super) fn thread_tab_title(&self, slot: u32) -> Option<SharedString> {
        let pane = self.tab_panes.get(self.tab_thread(slot)?)?;
        Some(pane.thread.title.clone().into())
    }

    /// A subagent's or helper's chat in the panel, followed and not typed into.
    pub(super) fn render_thread_tab(
        &self,
        slot: u32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let id = self.tab_thread(slot)?.clone();
        let pane = self.tab_panes.get(&id)?;
        let palette = theme::palette(cx);
        let (running, waiting) = self.split_state(&id);
        let native = self.engine.subagent(&id).ok().flatten();
        let running = running
            || native
                .as_ref()
                .is_some_and(|subagent| subagent.status.is_live());
        let model = native.as_ref().and_then(|subagent| subagent.model.clone());
        let state = if waiting {
            "Needs your answer"
        } else if running {
            "Working"
        } else {
            "Not working"
        };
        let main = id.clone();
        let header = h_flex()
            .flex_none()
            .min_w_0()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().child(pane.thread.title.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(match model {
                                Some(model) => format!("{state} · {model}"),
                                None => state.to_owned(),
                            }),
                    ),
            )
            .child(
                Button::new("thread-tab-main")
                    .outline()
                    .xsmall()
                    .flex_none()
                    .label("Open in main view")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_thread(&main, window, cx)),
                    ),
            );
        let body = self.pane_body(pane, &pane.items, running, false, cx);
        Some(
            v_flex()
                .id("thread-tab")
                .test_support()
                .size_full()
                .min_w_0()
                .child(header)
                .child(body)
                .children(self.pane_question(&id))
                .when(native.is_some(), |tab| {
                    tab.child(
                        div()
                            .flex_none()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(
                                "This subagent is read-only. Message the parent thread instead.",
                            ),
                    )
                })
                .into_any_element(),
        )
    }

    /// Whether the chat on screen is a subagent's, which takes no message.
    pub(super) fn viewing_subagent(&self, open: &OpenThread) -> bool {
        self.read_only(&open.thread.id)
    }

    /// Whether `id` is the subagent's chat on screen: nothing on it writes.
    pub(super) fn read_only(&self, id: &ThreadId) -> bool {
        self.open_subagent
            .as_ref()
            .is_some_and(|subagent| subagent.thread_id == *id)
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
        let middle = child.clone();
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
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    let other = event.modifiers().secondary(cx);
                    this.open_helper(&child, other, window, cx)
                }),
            )
            .on_mouse_down(
                gpui_kit::MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.open_helper(&middle, true, window, cx)),
            )
            .into_any_element()
    }
}

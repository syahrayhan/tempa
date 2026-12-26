//! Transcript actions that never change the underlying history.
use super::*;

pub(super) fn disclosure(
    id: SharedString,
    name: impl Into<SharedString>,
    expanded: bool,
) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .justify_start()
        .min_w_0()
        .icon(if expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        })
        .accessibility_label(name)
        .aria_expanded(expanded)
}

/// Keep the full row clickable, but left-align its content. The kit button
/// centers its own inner row: growing the caption slot leaves the icon
/// and caption at the leading edge instead of centering them as a pair.
pub(super) fn activity_disclosure(
    id: SharedString,
    name: impl Into<SharedString>,
    icon: IconName,
    expanded: bool,
    caption: impl IntoElement,
    cx: &App,
) -> Button {
    Button::new(id)
        .custom(timeline::quiet(cx))
        .small()
        .w_full()
        .min_w_0()
        .px_1()
        .justify_start()
        .accessibility_label(name)
        .aria_expanded(expanded)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(Icon::new(icon).size(px(16.)).flex_none())
                .child(
                    div()
                        .id("trace-caption")
                        .test_support()
                        .min_w_0()
                        .child(caption),
                )
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(12.))
                    .flex_none(),
                ),
        )
}

/// Preparing a turn and working on it occupy the same leading-edge lane.
pub(super) fn pending_status(label: impl Into<SharedString>, cx: &App) -> AnyElement {
    h_flex()
        .id("transcript-pending-status")
        .test_support()
        .w_full()
        .justify_start()
        .gap_2()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(Spinner::new().small())
        .child(div().id("status-label").test_support().child(label.into()))
        .into_any_element()
}

/// Non-expandable tool summaries stay plain text, not focusable fake buttons.
pub(super) struct TraceLine {
    pub(super) icon: IconName,
    pub(super) verb: &'static str,
    pub(super) subject: Option<SharedString>,
    pub(super) failed: bool,
}

impl TraceLine {
    /// A step without details to open.
    pub(super) fn plain(self, cx: &App) -> AnyElement {
        h_flex()
            .min_h(px(24.))
            .px_1()
            .gap_2()
            .text_color(cx.theme().muted_foreground)
            .child(Icon::new(self.icon).size(px(16.)).flex_none())
            .child(self.caption(cx))
            .into_any_element()
    }

    /// The head of a step whose details are something other than text.
    pub(super) fn head(
        self,
        id: SharedString,
        expanded: bool,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let name = match &self.subject {
            Some(subject) => format!("{} {subject}", self.verb),
            None => self.verb.to_owned(),
        };
        activity_disclosure(id, name, self.icon, expanded, self.caption(cx), cx)
            .on_click(toggle)
            .into_any_element()
    }

    fn caption(self, cx: &App) -> AnyElement {
        h_flex()
            .text_sm()
            .min_w_0()
            .gap_1p5()
            .child(
                div()
                    .flex_none()
                    .when(self.failed, |verb| verb.text_color(cx.theme().danger))
                    .child(self.verb),
            )
            .when_some(self.subject, |el, subject| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(subject),
                )
            })
            .into_any_element()
    }

    pub(super) fn disclosure(
        self,
        id: SharedString,
        body: Option<SharedString>,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let name = match &self.subject {
            Some(s) => format!("{} {s}", self.verb),
            None => self.verb.to_owned(),
        };
        let head = activity_disclosure(id, name, self.icon, body.is_some(), self.caption(cx), cx)
            .on_click(toggle);
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .gap_1p5()
            .text_sm()
            .child(head)
            .when_some(body, |el, text| {
                el.child(
                    div()
                        .ml(px(28.))
                        .px_3()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(palette.inset)
                        .text_xs()
                        .font_family(mono)
                        .text_color(palette.text_secondary)
                        .child(text),
                )
            })
            .into_any_element()
    }
}

impl Workspace {
    /// Retrying only prepares a new draft. In particular, it must never execute
    /// old prompts, replace current work, or run a command without Send.
    pub(super) fn retry_prompt_button(
        &self,
        item: &Item,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        if item.run_status != Some(perihelion_core::RunStatus::Failed)
            || item.text.is_empty()
            || self.read_only(&item.thread_id)
        {
            return None;
        }
        let id = item.id.clone();
        let thread = item.thread_id.clone();
        let busy = self.thread_busy(&thread);
        let dirty = self.composer_has_draft(cx);
        Some(
            Button::new(SharedString::from(format!("retry-prompt-{id}")))
                .ghost()
                .xsmall()
                .icon(IconName::RotateCcw)
                .label("Edit and retry")
                .disabled(dirty || busy)
                .tooltip(if dirty {
                    "Keep your current draft. Clear it before retrying."
                } else if busy {
                    "Wait for the current turn to finish."
                } else {
                    "Put this failed turn’s prompt in the composer without sending it."
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.thread_busy(&thread) || this.composer_has_draft(cx) {
                        return;
                    }
                    let Some(open) = this.open.as_ref().filter(|open| open.thread.id == thread)
                    else {
                        return;
                    };
                    let Some(item) = open.items.iter().find(|item| {
                        item.id == id && item.run_status == Some(perihelion_core::RunStatus::Failed)
                    }) else {
                        return;
                    };
                    let text = item.text.clone();
                    this.reply_draft = perihelion_core::ReplyContext::from_detail(
                        item.detail.as_ref(),
                    )
                    .map(|source| reply::ReplyDraft {
                        thread: thread.clone(),
                        source,
                    });
                    this.put_back_in_composer(&text, window, cx);
                    cx.notify();
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn activity_captions_stay_at_the_start_of_the_transcript_column(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Alignment", Isolation::ProjectRoot)
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        let make = |kind, text: &str, status| Item {
            id: ItemId::generate(),
            thread_id: thread.id.clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: text.into(),
            detail: None,
            status,
            run_status: None,
            created_at: 0,
        };
        let done = ItemStatus::Completed;
        let thought = make(ItemKind::Reasoning, "A short thought", done);
        let ran = make(ItemKind::CommandExecution, "Run `fmt`", done);
        let command = make(
            ItemKind::CommandExecution,
            "Run `check`",
            ItemStatus::InProgress,
        );
        let folded = make(ItemKind::CommandExecution, "Run `list`", done);
        let ids: Vec<SharedString> = vec![
            format!("thought-{}", thought.id).into(),
            format!("command-{}", ran.id).into(),
            format!("trace-run-{}", folded.id).into(),
            format!("command-{}", command.id).into(),
        ];
        let items = vec![
            thought,
            ran,
            make(ItemKind::AssistantMessage, "First reply", done),
            folded,
            make(ItemKind::ToolCall, "Read", done),
            make(ItemKind::Reasoning, "Done", done),
            make(ItemKind::AssistantMessage, "Second reply", done),
            command,
            make(ItemKind::AssistantMessage, "Third reply", done),
        ];
        cx.update(gpui_kit::init);
        let mut ws = None;
        let frame = cx.open_window(size(px(1380.), px(1024.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            ws = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let ws = ws.unwrap();
        cx.run_until_parked();
        for (width, sidebar, running) in [(1380., true, false), (820., false, true)] {
            cx.simulate_window_resize(frame.into(), size(px(width), px(1024.)));
            cx.run_until_parked();
            cx.update_window(frame.into(), |_, window, app| {
                ws.update(app, |view, cx| {
                    view.sidebar_open = sidebar;
                    view.preparing.insert(thread.id.clone());
                    let open = view.open.as_mut().unwrap();
                    open.running = running.then(|| "fixture".into());
                    open.items.clone_from(&items);
                    open.transcript.changed(0);
                    cx.notify();
                });
                window.render_frame(app);
                let footer = window.find("transcript-pending-status").bounds();
                let label = window
                    .within("transcript-pending-status")
                    .find("status-label")
                    .bounds();
                assert!(footer.size.width > px(150.));
                assert!(label.left() >= footer.left() && label.left() < footer.left() + px(48.));
                for id in &ids {
                    let button = window.find(id.clone()).bounds();
                    let caption = window.within(id.clone()).find("trace-caption").bounds();
                    assert_eq!(button.left(), footer.left(), "{id} uses a different column");
                    assert!(
                        button.size.width > px(150.),
                        "{id} lost its row-wide hit target"
                    );
                    assert!(
                        caption.left() >= button.left() && caption.left() < button.left() + px(48.),
                        "{id} caption {caption:?} is not at the start of row {button:?}"
                    );
                }
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn transcript_actions_work_with_pointer_keyboard_and_reduced_motion(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Actions fixture", Isolation::ProjectRoot)
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        let make = |kind, text: &str| Item {
            id: ItemId::generate(),
            thread_id: thread.id.clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: text.into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: Some(perihelion_core::RunStatus::Failed),
            created_at: 0,
        };
        let prompt = make(ItemKind::UserMessage, "my original prompt");
        let thought = make(ItemKind::Reasoning, "inspection fixture");
        let reply = make(ItemKind::AssistantMessage, "**Markdown**\nsecond line");
        let thought_id = SharedString::from(format!("thought-{}", thought.id));
        let retry_id = SharedString::from(format!("retry-prompt-{}", prompt.id));
        let copy_id = SharedString::from(format!("copy-reply-{}", reply.id));
        cx.update(gpui_kit::init);
        let mut ws = None;
        let frame = cx.open_window(size(px(1380.), px(940.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            ws = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let ws = ws.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            ws.update(app, |view, cx| {
                let open = view.open.as_mut().unwrap();
                assert_eq!(open.thread.id, thread.id);
                open.items = vec![prompt.clone(), thought.clone(), reply.clone()];
                open.transcript.changed(0);
                cx.notify();
            });
            window.render_frame(app);
            let fold = SharedString::from(format!("turn-fold-{}", reply.id));
            assert!(window.try_find(thought_id.clone()).is_none());
            window.click(fold.clone(), app);
            assert_eq!(window.find(fold).expanded(), Some(true));
            assert_eq!(window.find(thought_id.clone()).expanded(), Some(false));
            window.drag_to(thought_id.clone(), "attach", app);
            assert!(
                !ws.read(app)
                    .open
                    .as_ref()
                    .unwrap()
                    .expanded
                    .contains(&thought.id)
            );
            window.click(thought_id.clone(), app);
            assert_eq!(window.find(thought_id.clone()).expanded(), Some(true));
            app.set_reduce_motion(true);
            for _ in 0..160 {
                if window.find(thought_id.clone()).focused() == Some(true) {
                    break;
                }
                window.focus_next(app);
                window.render_frame(app);
            }
            assert_eq!(window.find(thought_id.clone()).focused(), Some(true));
            window.press("space", app);
            assert_eq!(window.find(thought_id.clone()).expanded(), Some(false));
            let copy_bounds = window.find(copy_id.clone()).bounds();
            window.click(copy_id.clone(), app);
            assert_eq!(
                app.read_from_clipboard().and_then(|s| s.text()),
                Some(reply.text.clone())
            );
            assert_eq!(window.find(copy_id).bounds(), copy_bounds);
            window.click(retry_id.clone(), app);
            assert_eq!(
                ws.read(app).composer.read(app).value().as_str(),
                prompt.text
            );
            assert!(ws.read(app).composer.focus_handle(app).is_focused(window));
            assert_eq!(window.find(retry_id.clone()).disabled(), Some(true));
            window.input(" custom", app);
            let amended = ws.read(app).composer.read(app).value().to_string();
            assert_eq!(amended, "my original prompt custom");
            window.click(retry_id, app);
            assert_eq!(ws.read(app).composer.read(app).value().as_str(), amended);
            assert!(ws.read(app).live.is_empty());
            assert!(ws.read(app).preparing.is_empty());
            assert_eq!(ws.read(app).open.as_ref().unwrap().items.len(), 3);
        })
        .unwrap();
    }
}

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

/// Non-expandable tool summaries stay plain text, not focusable fake buttons.
pub(super) struct TraceLine {
    pub(super) verb: &'static str,
    pub(super) subject: Option<SharedString>,
    pub(super) failed: bool,
}

impl TraceLine {
    pub(super) fn caption(self, cx: &App) -> AnyElement {
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        h_flex()
            .text_sm()
            .min_w_0()
            .gap_1p5()
            .child(
                div()
                    .flex_none()
                    .text_color(if self.failed {
                        palette.removed
                    } else {
                        palette.text_secondary
                    })
                    .child(self.verb),
            )
            .when_some(self.subject, |el, s| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family(mono.clone())
                        .child(s),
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
        let head = disclosure(id, name, body.is_some())
            .w_full()
            .child(self.caption(cx))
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
        if item.run_status != Some(tempa_core::RunStatus::Failed) || item.text.is_empty() {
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
                        item.id == id && item.run_status == Some(tempa_core::RunStatus::Failed)
                    }) else {
                        return;
                    };
                    let text = item.text.clone();
                    this.reply_draft = tempa_core::ReplyContext::from_detail(item.detail.as_ref())
                        .map(|source| reply::ReplyDraft {
                            thread: thread.clone(),
                            source,
                        });
                    this.composer.update(cx, |state, cx| {
                        let end = text.len();
                        state.set_value(text, window, cx);
                        state.set_selected_range(end..end, cx);
                        state.focus(window, cx);
                    });
                    this.flush_composer_draft(cx);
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
            run_status: Some(tempa_core::RunStatus::Failed),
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

//! Conversation-local Reply affordances and the cancellable composer preview.

use super::*;
use tempa_core::{ReplyContext, Role};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReplyDraft {
    pub(super) thread: ThreadId,
    pub(super) source: ReplyContext,
}

fn author(role: Role) -> &'static str {
    match role {
        Role::User => "You",
        Role::Assistant => "Assistant",
    }
}

impl Workspace {
    pub(super) fn check_reply_draft(
        &mut self,
        composer: &ComposerDraft,
        cx: &mut Context<Self>,
    ) -> bool {
        if composer.reply.as_ref().is_none_or(|draft| {
            self.open.as_ref().is_some_and(|open| {
                open.thread.id == draft.thread
                    && draft
                        .source
                        .resolve(&draft.thread, &open.items)
                        .and_then(|ix| ReplyContext::from_source(&open.items[ix]))
                        .as_ref()
                        == Some(&draft.source)
            })
        }) {
            return true;
        }
        self.notice = Some(
            "The reply's source changed or is unavailable. Cancel the reply or select it again."
                .into(),
        );
        cx.notify();
        false
    }

    pub(super) fn reply_action(&self, item: &Item, cx: &Context<Self>) -> Option<Button> {
        if !ReplyContext::can_reply_to(item) {
            return None;
        }
        let thread = item.thread_id.clone();
        let source_id = item.id.clone();
        let created_at = item.created_at;
        let label = match item.kind.role() {
            Role::User => "Reply to user message",
            Role::Assistant => "Reply to assistant message",
        };
        Some(
            Button::new(SharedString::from(format!("reply-action-{}", item.id)))
                .ghost()
                .xsmall()
                .label("Reply")
                .accessibility_label(label)
                .tooltip(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose_reply(&thread, &source_id, created_at, window, cx);
                })),
        )
    }

    fn choose_reply(
        &mut self,
        thread: &ThreadId,
        source_id: &ItemId,
        created_at: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.as_ref().filter(|open| &open.thread.id == thread) else {
            return;
        };
        let Some(ix) = ReplyContext::locate_source(thread, &open.items, source_id, created_at)
        else {
            return;
        };
        let Some(source) = ReplyContext::from_source(&open.items[ix]) else {
            return;
        };
        self.reply_draft = Some(ReplyDraft {
            thread: thread.clone(),
            source,
        });
        self.composer
            .update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    fn jump_to_reply(&mut self, target: &ReplyDraft, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self
            .open
            .as_ref()
            .filter(|open| open.thread.id == target.thread)
        else {
            return;
        };
        if target.source.resolve(&target.thread, &open.items).is_none() {
            self.notice = Some("The reply's source is no longer available.".into());
            cx.notify();
            return;
        }
        self.smooth_scroll_to(
            scroll::Destination::Message {
                thread: target.thread.clone(),
                source: target.source.clone(),
            },
            window,
            cx,
        );
    }

    pub(super) fn render_reply_draft(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let draft = self.reply_draft.as_ref()?;
        let open = self
            .open
            .as_ref()
            .filter(|open| open.thread.id == draft.thread)?;
        let available = draft.source.resolve(&draft.thread, &open.items).is_some();
        Some(
            h_flex()
                .id("composer-reply")
                .min_w_0()
                .w_full()
                .gap_1()
                .px_2()
                .py_1()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(theme::palette(cx).inset)
                .child(
                    self.reply_link("composer-reply-source".into(), draft, available, cx)
                        .flex_1(),
                )
                .child(
                    Button::new("cancel-composer-reply")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label("Cancel reply")
                        .tooltip("Cancel reply (keep draft text)")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reply_draft = None;
                            this.composer
                                .update(cx, |editor, cx| editor.focus(window, cx));
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_sent_reply(
        &self,
        item: &Item,
        open: &OpenThread,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let source = ReplyContext::from_detail(item.detail.as_ref())?;
        let available = source.resolve(&open.thread.id, &open.items).is_some();
        let id = SharedString::from(format!("reply-source-{}", item.id));
        let target = ReplyDraft {
            thread: item.thread_id.clone(),
            source,
        };
        Some(
            div()
                .min_w_0()
                .mb_1()
                .rounded(cx.theme().radius)
                .border_l_2()
                .border_color(theme::palette(cx).accent)
                .bg(theme::palette(cx).inset)
                .child(self.reply_link(id, &target, available, cx).w_full())
                .into_any_element(),
        )
    }

    fn reply_link(
        &self,
        id: SharedString,
        draft: &ReplyDraft,
        available: bool,
        cx: &Context<Self>,
    ) -> Button {
        let name = author(draft.source.author);
        let caption = if available {
            format!("Reply to {name}")
        } else {
            format!("Reply to {name} · source unavailable")
        };
        let mut excerpt = draft.source.excerpt.clone();
        if draft.source.truncated {
            excerpt.push('…');
        }
        let label = format!("{caption}: {excerpt}");
        let target = draft.clone();
        Button::new(id)
            .ghost()
            .xsmall()
            .min_w_0()
            .h_auto()
            .justify_start()
            .py_1()
            .disabled(!available)
            .accessibility_label(label)
            .tooltip(if available {
                "Jump to the original message"
            } else {
                "The original message is no longer available in this chat"
            })
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .items_start()
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .font_semibold()
                            .text_xs()
                            .child(caption),
                    )
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(excerpt),
                    ),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.jump_to_reply(&target, window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    fn item(thread: &ThreadId, kind: ItemKind, text: String, time: i64) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: thread.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind,
            text,
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: time,
        }
    }

    #[gpui_kit::test]
    fn reply_is_thread_local_and_restores_queued_editor_state(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(work.path()).unwrap();
        let a = engine
            .create_thread(&project.id, "A", Isolation::ProjectRoot)
            .unwrap();
        let b = engine
            .create_thread(&project.id, "B", Isolation::ProjectRoot)
            .unwrap();
        let user = item(&a.id, ItemKind::UserMessage, "@ray cek ini".into(), 1);
        let assistant = item(&a.id, ItemKind::AssistantMessage, "Only A answer".into(), 2);
        let other = item(&b.id, ItemKind::AssistantMessage, "Only B answer".into(), 1);
        for message in [&user, &assistant, &other] {
            engine.store().insert_item(message).unwrap();
        }
        cache_agents_for_test(&engine);
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1300.), px(900.)), |w, app| {
            let ws = app.new(|ctx| Workspace::new(engine.clone(), data.path().into(), w, ctx));
            view = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            view.update(app, |ws, ctx| ws.open_thread(&a.id, w, ctx));
            w.render_frame(app);
            w.click(SharedString::from(format!("reply-action-{}", user.id)), app);
            assert_eq!(
                view.read(app).reply_draft.as_ref().unwrap().source.excerpt,
                "@ray cek ini"
            );
            let assistant_action = SharedString::from(format!("reply-action-{}", assistant.id));
            for _ in 0..160 {
                if w.find(assistant_action.clone()).focused() == Some(true) {
                    break;
                }
                w.focus_next(app);
                w.render_frame(app);
            }
            assert_eq!(w.find(assistant_action).focused(), Some(true));
            w.press("space", app);
            assert!(view.read(app).composer.focus_handle(app).is_focused(w));
            w.input("Keep this reply", app);
            view.update(app, |ws, ctx| {
                ws.attached_files.push("selected.txt".into());
                assert!(ws.paste_chat_reference(b.id.as_str(), ctx));
            });
            w.render_frame(app);
            w.click("select-chat-quote-0", app);
            w.render_frame(app);
            w.click("attach-chat-reference", app);
            let original = view.read(app).current_draft(app);
            assert_eq!(
                original.reply.as_ref().unwrap().source.source_id,
                assistant.id
            );
            assert_eq!(original.references.len(), 1);
            assert!(engine.store().list_runs(&a.id).unwrap().is_empty());

            view.update(app, |ws, ctx| {
                ws.open_thread(&b.id, w, ctx);
                ws.choose_reply(&a.id, &assistant.id, assistant.created_at, w, ctx);
                assert!(ws.current_draft(ctx).is_empty());
                ws.open_thread(&a.id, w, ctx);
                assert_eq!(ws.current_draft(ctx), original);

                let queue_id = ws.queue.push_draft(a.id.clone(), original.clone());
                ws.apply_composer_draft(
                    ComposerDraft {
                        text: "Newer draft".into(),
                        ..ComposerDraft::default()
                    },
                    false,
                    w,
                    ctx,
                );
                ws.edit_queued(queue_id, w, ctx);
                assert_eq!(ws.current_draft(ctx), original);
                assert_eq!(
                    ws.spare_drafts.get(&a.id).unwrap().front().unwrap().text,
                    "Newer draft"
                );
            });
            w.render_frame(app);
            for _ in 0..160 {
                if w.find("cancel-composer-reply").focused() == Some(true) {
                    break;
                }
                w.focus_next(app);
                w.render_frame(app);
            }
            assert_eq!(w.find("cancel-composer-reply").focused(), Some(true));
            w.press("space", app);
            assert!(view.read(app).composer.focus_handle(app).is_focused(w));
            let draft = view.read(app).current_draft(app);
            assert_eq!(draft.text, "Keep this reply");
            assert_eq!(draft.files, ["selected.txt"]);
            assert_eq!(draft.references.len(), 1);
            assert!(draft.reply.is_none());
            assert!(engine.store().list_runs(&a.id).unwrap().is_empty());
            assert!(engine.store().list_runs(&b.id).unwrap().is_empty());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn distant_reply_jump_keeps_reader_intent_during_queue_dispatch_and_new_output(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(work.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Long reply fixture", Isolation::ProjectRoot)
            .unwrap();
        cache_agents_for_test(&engine);
        let original = item(
            &thread.id,
            ItemKind::AssistantMessage,
            "Find this exact assistant message.".into(),
            5,
        );
        for n in 0..256 {
            let entry = if n == 5 {
                original.clone()
            } else {
                item(
                    &thread.id,
                    ItemKind::AssistantMessage,
                    format!(
                        "Message {n}\n\n{}",
                        "Content with variable row height. ".repeat(3 + n as usize % 19)
                    ),
                    n,
                )
            };
            engine.store().insert_item(&entry).unwrap();
        }
        let mut reply = item(
            &thread.id,
            ItemKind::UserMessage,
            "Following up".into(),
            300,
        );
        reply.detail = Some(serde_json::json!({
            (tempa_core::REPLY_DETAIL_KEY): ReplyContext::from_source(&original).unwrap()
        }));
        engine.store().insert_item(&reply).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1100.), px(700.)), |w, app| {
            let ws = app.new(|ctx| Workspace::new(engine, data.path().into(), w, ctx));
            view = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let link = SharedString::from(format!("reply-source-{}", reply.id));
        let list = cx
            .update_window(handle.into(), |_, w, app| {
                w.render_frame(app);
                let list = view.read(app).transcript_scroll.clone();
                assert!(list.logical_scroll_top().item_ix > 240);
                w.click(link, app);
                view.update(app, |ws, ctx| {
                    assert!(ws.scroll_anim.is_some());
                    assert!(!list.is_following_tail());
                    // No real agent is run, but dispatch takes the same launch
                    // path as the real queue, before its asynchronous rejection.
                    let fixture = ws
                        .providers
                        .all
                        .iter_mut()
                        .find(|choice| choice.offline)
                        .unwrap();
                    fixture.available = true;
                    fixture.launch.program =
                        data.path().join("not-installed").to_string_lossy().into();
                    ws.bound_scope = Some(fixture.provider_scope());
                    ws.refresh_picker();
                    ws.queue.push(thread.id.clone(), "Queued follow-up".into());
                    ws.dispatch_queued(w, ctx);
                    assert!(ws.preparing.contains(&thread.id));
                    assert!(
                        ws.scroll_anim.is_some(),
                        "queue dispatch must not cancel the jump"
                    );
                    assert!(!list.is_following_tail());
                });
                list
            })
            .unwrap();
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(320));
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            w.render_frame(app);
            view.update(app, |ws, ctx| {
                let open = ws.open.as_mut().unwrap();
                let changed = upsert(
                    &mut open.items,
                    item(
                        &thread.id,
                        ItemKind::AssistantMessage,
                        "Later stream output".into(),
                        999,
                    ),
                );
                open.transcript.changed(changed);
                ctx.notify();
            });
            w.render_frame(app);
            assert_eq!(
                list.logical_scroll_top(),
                gpui_kit::ListOffset {
                    item_ix: 5,
                    offset_in_item: px(0.)
                }
            );
            assert!(!list.is_following_tail());
        })
        .unwrap();

        cx.update_window(handle.into(), |_, w, app| {
            app.set_reduce_motion(true);
            view.update(app, |ws, ctx| {
                let open = ws.open.as_mut().unwrap();
                open.items.retain(|item| item.id != original.id);
                open.transcript.changed(0);
                ws.smooth_scroll_to(scroll::Destination::Tail, w, ctx);
            });
            w.render_frame(app);
            let link = SharedString::from(format!("reply-source-{}", reply.id));
            assert_eq!(w.find(link).disabled(), Some(true));
            assert!(list.is_following_tail());
        })
        .unwrap();
    }

    fn cache_agents_for_test(engine: &Engine) {
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
    }
}

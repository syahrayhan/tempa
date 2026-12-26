//! A SnapShot arrives: into the draft on screen, else a new chat of the
//! project used last. It only ever goes into a draft, never into a turn.

use std::sync::Arc;

use super::*;
use crate::snapshot::Captured;

impl Workspace {
    pub(super) fn take_snapshot(
        &mut self,
        captured: Result<Box<Captured>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let captured = match captured {
            Ok(captured) => captured,
            Err(why) => {
                self.notice = Some(format!("Snapshot failed. {why}").into());
                return;
            }
        };
        let open = self.open.as_ref().filter(|open| {
            open.thread.status != perihelion_core::ThreadStatus::Archived
                && self
                    .projects
                    .iter()
                    .any(|entry| entry.project.id == open.project.id && !entry.meta.archived)
        });
        if let Some(thread) = open.map(|open| open.thread.id.clone()) {
            return self.attach_snapshot(thread, captured, window, cx);
        }
        let last_used = (self.projects.iter())
            .filter(|entry| !entry.meta.archived && !entry.scratch)
            .max_by_key(|entry| entry.threads.iter().map(|t| t.updated_at).max())
            .map(|entry| entry.project.id.clone());
        let Some(project) = last_used else {
            crate::snapshot::discard(&captured.taken.path);
            self.notice = Some(
                "Snapshot taken, but no project is available. Add a project, then capture the \
                 window again."
                    .into(),
            );
            return;
        };
        match self.empty_idle_thread(&project) {
            Some(thread) => {
                self.open_thread(&thread, window, cx);
                self.attach_snapshot(thread, captured, window, cx);
            }
            None => self.new_chat_then(project, window, cx, |this, thread, window, cx| {
                this.attach_snapshot(thread.clone(), captured, window, cx)
            }),
        }
    }

    /// Adds the picture to the draft of `thread`, made to fit the composer's
    /// limits first, so that its source stays with the file that is attached.
    fn attach_snapshot(
        &mut self,
        thread: ThreadId,
        captured: Box<Captured>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workdir) = self.draft_workdir(&thread) else {
            crate::snapshot::discard(&captured.taken.path);
            self.notice = Some("Snapshot failed. The chat's folder is missing.".into());
            return;
        };
        let resize = self.settings.resize_image_attachments;
        *self.paste.attaching.entry(thread.clone()).or_default() += 1;
        cx.spawn_in(window, async move |this, cx| {
            let taken = captured.taken.path.clone();
            let path = cx
                .background_spawn(async move { composer_limits::fitted(taken, resize) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.attached(&thread);
                this.attach_to_draft(&thread, std::slice::from_ref(&path), &workdir, true, cx);
                let on_screen = this.open.as_ref().is_some_and(|o| o.thread.id == thread);
                let origins = if on_screen {
                    Some(&mut this.attachment_origins)
                } else {
                    (this.drafts.get_mut(&thread)).map(|draft| &mut draft.attachment_origins)
                };
                let origin = origins
                    .and_then(|origins| origins.get_mut(&util::attachment_label(&path, &workdir)));
                match origin {
                    Some(origin) => origin.snap = Some(Arc::new(captured.source)),
                    None => {
                        crate::snapshot::discard(&path);
                        this.notice.get_or_insert(
                            "Remove an attachment, then try this capture again.".into(),
                        );
                    }
                }
                if on_screen {
                    this.schedule_composer_draft_save(cx);
                    this.composer
                        .update(cx, |state, cx| state.focus(window, cx));
                } else if let Some(draft) = this.drafts.get(&thread) {
                    this.persist_composer_draft(&thread, draft);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::fake::{Fake, window};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_core::{SENT_ATTACHMENTS_DETAIL_KEY, SentAttachments};
    use perihelion_engine::SnapShortcut;

    struct Fixture {
        workspace: Entity<Workspace>,
        engine: Engine,
        thread: ThreadId,
        fake: Arc<Fake>,
        _folders: [tempfile::TempDir; 2],
    }

    /// A window on one empty chat, with SnapShots on and a screen that is
    /// not this computer's.
    fn open(cx: &mut TestAppContext) -> Fixture {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
            .unwrap()
            .id;
        engine
            .update_settings(|settings| {
                settings.onboarding_completed = true;
                settings.recover_composer_drafts = true;
                settings.snap_shot.enabled = true;
                settings.snap_shot.shortcut = SnapShortcut::Chord("ctrl-shift-2".into());
            })
            .unwrap();
        let fake = Fake::new(vec![window(7, "main.rs", 400., 300.)], (400, 300));
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
            crate::snapshot::install(fake.clone(), app);
        });
        let workspace = show(cx, engine.clone(), data.path());
        Fixture {
            workspace,
            engine,
            thread,
            fake,
            _folders: [data, folder],
        }
    }

    fn show(cx: &mut TestAppContext, engine: Engine, data: &std::path::Path) -> Entity<Workspace> {
        let mut owner = None;
        let data = data.to_path_buf();
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data, window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = owner.unwrap();
        // As main.rs does: captures go to this window.
        cx.update(|app| incoming::take_incoming(frame.into(), &workspace, app));
        cx.run_until_parked();
        workspace
    }

    fn press(fake: &Fake) {
        let fire = fake.lock().fire.clone().expect("a registered shortcut");
        let _ = fire.try_send(());
    }

    /// The sources of the pictures attached to the draft on screen.
    fn attached(
        cx: &mut TestAppContext,
        workspace: &Entity<Workspace>,
    ) -> Vec<(
        String,
        Option<Arc<perihelion_engine::snapshots::SnapShotSource>>,
    )> {
        cx.update(|app| {
            let workspace = workspace.read(app);
            workspace
                .attached_files
                .iter()
                .map(|file| {
                    let origin = workspace.attachment_origins.get(file);
                    (file.clone(), origin.and_then(|origin| origin.snap.clone()))
                })
                .collect()
        })
    }

    #[gpui_kit::test]
    fn a_snapshot_joins_the_draft_with_its_source_and_survives_a_restart(cx: &mut TestAppContext) {
        let fixture = open(cx);
        press(&fixture.fake);
        // A second press while the first picture is being taken adds nothing.
        press(&fixture.fake);
        cx.run_until_parked();

        let files = attached(cx, &fixture.workspace);
        assert_eq!(files.len(), 1);
        let source = files[0].1.clone().expect("the source of the picture");
        assert_eq!(source.app_name, "Editor");
        assert_eq!(source.window_title, "main.rs");
        assert_eq!(source.app_identifier.as_deref(), Some("com.example.editor"));
        assert!(source.accessibility.is_some());
        assert_eq!(fixture.fake.lock().captured, vec![7]);
        // It only went into the draft.
        let view = fixture.engine.thread_view(&fixture.thread).unwrap();
        assert!(view.items.is_empty());

        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        let data = fixture._folders[0].path();
        let again = show(cx, fixture.engine.clone(), data);
        let restored = attached(cx, &again);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].1.as_deref(), Some(&*source));
    }

    /// Stores a sent message with what the draft on screen has attached, as
    /// sending does, without starting an agent.
    fn sent(cx: &mut TestAppContext, fixture: &Fixture) -> Item {
        let id = ItemId::generate();
        let (entries, more) = cx.update(|app| {
            fixture.workspace.update(app, |ws, cx| {
                let workdir = ws.open.as_ref().unwrap().workdir.clone();
                let draft = ws.current_draft(cx);
                composer_attachments::AttachmentSelection::from_draft(&draft).record(&workdir)
            })
        });
        let attachments = SentAttachments {
            thread_id: fixture.thread.clone(),
            message_id: id.clone(),
            entries,
            more,
        };
        let item = Item {
            id,
            thread_id: fixture.thread.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind: ItemKind::UserMessage,
            text: "Why is this red?".into(),
            detail: Some(serde_json::json!({ SENT_ATTACHMENTS_DETAIL_KEY: attachments })),
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 1,
        };
        fixture.engine.store().insert_item(&item).unwrap();
        item
    }

    #[gpui_kit::test]
    fn the_card_shows_the_apps_icon_before_and_after_sending(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let frame = cx.update(|app| app.windows()[0]);
        press(&fixture.fake);
        cx.run_until_parked();
        let files = attached(cx, &fixture.workspace);
        let source = files[0].1.clone().unwrap();
        let icon = source.app_icon.clone().expect("the app's icon");
        assert!(icon.starts_with("data:image/png;base64,"));
        cx.update_window(frame, |_, window, app| {
            window.render_frame(app);
            assert!(window.find("snapshot-icon-draft-0").visible());
        })
        .unwrap();

        let item = sent(cx, &fixture);
        let saved = SentAttachments::from_item(&item, &fixture.thread).unwrap();
        let from = saved.entries[0].captured.clone().unwrap();
        assert_eq!(snapshot_card::sent_source(&from), *source);
        let again = show(cx, fixture.engine.clone(), fixture._folders[0].path());
        let frame = cx.update(|app| *app.windows().last().unwrap());
        cx.update_window(frame, |_, window, app| {
            again.update(app, |ws, cx| ws.open_thread(&fixture.thread, window, cx));
            window.render_frame(app);
            let card = format!("snapshot-icon-{}-0", item.id);
            assert!(window.find(SharedString::from(card)).visible());
        })
        .unwrap();
    }

    fn click(cx: &mut TestAppContext, frame: gpui_kit::AnyWindowHandle, id: &str) {
        let id = SharedString::from(id.to_owned());
        cx.update_window(frame, |_, window, app| {
            window.render_frame(app);
            window.click(id, app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn shows(cx: &mut TestAppContext, frame: gpui_kit::AnyWindowHandle, id: &str) {
        let id = SharedString::from(id.to_owned());
        cx.update_window(frame, |_, window, app| {
            window.render_frame(app);
            assert!(window.find(id).visible());
        })
        .unwrap();
    }

    /// The bytes of the picture on the clipboard.
    fn copied(cx: &mut TestAppContext) -> Vec<u8> {
        let item = cx.read_from_clipboard().expect("something copied");
        match item.entries().first() {
            Some(gpui_kit::ClipboardEntry::Image(image)) => image.bytes.clone(),
            other => panic!("not a picture: {other:?}"),
        }
    }

    #[gpui_kit::test]
    fn a_copied_snapshot_pasted_back_is_a_capture_again(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let frame = cx.update(|app| app.windows()[0]);
        press(&fixture.fake);
        cx.run_until_parked();
        let files = attached(cx, &fixture.workspace);
        let source = files[0].1.clone().unwrap();

        click(cx, frame, "snapshot-contents-draft-0");
        shows(cx, frame, "snapshot-data-draft-0");
        click(cx, frame, "snapshot-copy-draft-0");
        let picture = copied(cx);
        let workdir = cx.update(|app| {
            let ws = fixture.workspace.read(app);
            ws.open.as_ref().unwrap().workdir.clone()
        });
        assert_eq!(picture, std::fs::read(workdir.join(&files[0].0)).unwrap());

        cx.update(|app| {
            fixture.workspace.update(app, |ws, cx| {
                // Another picture is only a picture.
                let mut other = picture.clone();
                other.push(0);
                let pasted = vec![("png", picture.clone()), ("png", other)];
                ws.paste_attachments(pasted, Vec::new(), cx);
            })
        });
        cx.run_until_parked();
        let files = attached(cx, &fixture.workspace);
        assert_eq!(files.len(), 3);
        assert_eq!(files[1].1.as_deref(), Some(&*source));
        assert_eq!(files[2].1, None);
    }

    #[gpui_kit::test]
    fn the_enlarged_picture_and_the_sent_message_show_and_copy_its_data(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let frame = cx.update(|app| app.windows()[0]);
        press(&fixture.fake);
        cx.run_until_parked();

        click(cx, frame, "preview-attachment-0");
        click(cx, frame, "snapshot-view-toggle");
        shows(cx, frame, "snapshot-data-viewer");
        click(cx, frame, "snapshot-copy-viewer");
        let picture = copied(cx);
        click(cx, frame, "close-attachment-preview");

        let item = sent(cx, &fixture);
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
        let again = show(cx, fixture.engine.clone(), fixture._folders[0].path());
        let frame = cx.update(|app| *app.windows().last().unwrap());
        cx.update_window(frame, |_, window, app| {
            again.update(app, |ws, cx| ws.open_thread(&fixture.thread, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        click(cx, frame, &format!("snapshot-contents-{}-0", item.id));
        shows(cx, frame, &format!("snapshot-data-{}-0", item.id));
        click(cx, frame, &format!("snapshot-copy-{}-0", item.id));
        assert_eq!(copied(cx), picture);
    }

    #[gpui_kit::test]
    fn a_source_that_cannot_be_read_costs_only_itself(cx: &mut TestAppContext) {
        let fixture = open(cx);
        press(&fixture.fake);
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        let store = fixture.engine.store();
        let mut saved = store
            .saved_composer_draft(&fixture.thread)
            .unwrap()
            .unwrap();
        saved.text = "Why is this red?".into();
        saved.files[0].snap = Some("{".into());
        store.save_composer_draft(&fixture.thread, &saved).unwrap();

        let data = fixture._folders[0].path();
        let again = show(cx, fixture.engine.clone(), data);
        let restored = attached(cx, &again);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].1, None);
        let text = cx.update(|app| again.read(app).composer.read(app).value().to_string());
        assert_eq!(text, "Why is this red?");
    }

    #[gpui_kit::test]
    fn a_capture_flashes_over_its_window_unless_less_motion_is_wanted(cx: &mut TestAppContext) {
        let fixture = open(cx);
        let windows = cx.update(|app| app.windows().len());
        press(&fixture.fake);
        cx.run_until_parked();
        assert_eq!(cx.update(|app| app.windows().len()), windows + 1);
        assert_eq!(fixture.fake.lock().passed, 1);
        // It goes away by itself and takes nothing with it.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(cx.update(|app| app.windows().len()), windows);

        cx.update(|app| app.set_reduce_motion(true));
        press(&fixture.fake);
        cx.run_until_parked();
        assert_eq!(fixture.fake.lock().passed, 1);
    }

    #[gpui_kit::test]
    fn with_no_chat_open_the_project_used_last_takes_it(cx: &mut TestAppContext) {
        let fixture = open(cx);
        cx.update(|app| fixture.workspace.update(app, |ws, _| ws.open = None));
        press(&fixture.fake);
        cx.run_until_parked();

        let project = cx.update(|app| {
            let ws = fixture.workspace.read(app);
            ws.open.as_ref().map(|open| open.project.id.clone())
        });
        let used_last = fixture
            .engine
            .thread_view(&fixture.thread)
            .unwrap()
            .project
            .id;
        assert_eq!(project, Some(used_last));
        assert_eq!(attached(cx, &fixture.workspace).len(), 1);
    }

    #[gpui_kit::test]
    fn a_failed_or_unwanted_capture_leaves_the_draft_alone(cx: &mut TestAppContext) {
        let fixture = open(cx);
        fixture.fake.lock().windows.clear();
        press(&fixture.fake);
        cx.run_until_parked();
        assert!(attached(cx, &fixture.workspace).is_empty());
        let notice = cx.update(|app| fixture.workspace.read(app).notice.clone());
        assert!(notice.is_some_and(|notice| notice.starts_with("Snapshot failed.")));

        // Turned off: the hot key is released and nothing is taken.
        cx.update(|app| {
            crate::snapshot::sync(&perihelion_engine::SnapShotSettings::default(), app)
        });
        cx.run_until_parked();
        assert_eq!(fixture.fake.lock().released, 1);
        assert!(fixture.fake.lock().captured.is_empty());
    }
}

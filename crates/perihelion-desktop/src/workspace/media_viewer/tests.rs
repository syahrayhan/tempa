use super::*;
use gpui_kit::{
    ClipboardItem, TestAppContext,
    base::Root,
    size,
    test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use perihelion_engine::Isolation;
use std::path::Path;

pub(super) struct Fixture {
    pub(super) workspace: Entity<Workspace>,
    pub(super) window: gpui_kit::AnyWindowHandle,
    pub(super) checkout: PathBuf,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

/// A chat whose draft holds a red, a green and a text file.
pub(super) fn open(cx: &mut TestAppContext) -> Fixture {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let checkout = folder.path().canonicalize().unwrap();
    image::RgbImage::from_pixel(600, 300, image::Rgb([200, 20, 20]))
        .save(checkout.join("red.png"))
        .unwrap();
    image::RgbImage::from_pixel(80, 40, image::Rgb([20, 200, 20]))
        .save(checkout.join("green.png"))
        .unwrap();
    std::fs::write(checkout.join("notes.txt"), "notes").unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let project = engine.add_project(&checkout).unwrap();
    let thread = engine
        .create_thread(&project.id, "Pictures", Isolation::ProjectRoot)
        .unwrap()
        .id;
    cx.update(|app| {
        gpui_kit::init(app);
        crate::workspace::init(app);
    });
    let mut view = None;
    let window = cx.open_window(size(px(1240.), px(820.)), |window, app| {
        let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
        view = Some(entity.clone());
        Root::new(entity, window, app)
    });
    let workspace = view.unwrap();
    cx.update_window(window.into(), |_, window, app| {
        workspace.update(app, |ws, cx| {
            ws.open_thread(&thread, window, cx);
            let files = ["red.png", "notes.txt", "green.png"].map(|f| checkout.join(f));
            let workdir = checkout.clone();
            ws.attach_to_draft(&thread, &files, &workdir, false, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    Fixture {
        workspace,
        window: window.into(),
        checkout,
        _dirs: (data, folder),
    }
}

pub(super) fn frame(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    act: impl FnOnce(&mut Window, &mut App),
) {
    cx.run_until_parked();
    cx.update_window(fixture.window, |_, window, app| {
        window.render_frame(app);
        act(window, app);
    })
    .unwrap();
    cx.run_until_parked();
}

fn label(window: &mut Window) -> String {
    window
        .find("media-name")
        .label()
        .unwrap_or_default()
        .to_owned()
}

#[gpui_kit::test]
fn the_drafts_pictures_are_a_gallery_without_a_frame(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| {
        assert!(w.find("media-viewer").visible());
        let whole = w.viewport_size();
        assert_eq!(w.find("media-viewer").bounds().size, whole);
        assert_eq!(label(w), "red.png (1/2)");
        assert!(w.find("attachment-preview-image").visible());
        // The text file is not one of them.
        w.press("right", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(label(w), "green.png (2/2)");
        w.press("right", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(label(w), "red.png (1/2)");
        w.press("left", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(label(w), "green.png (2/2)");
        w.click("media-previous", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(label(w), "red.png (1/2)");
        w.press("escape", app);
    });
    frame(cx, &fixture, |w, app| {
        assert!(!w.has_active_dialog(app));
        assert!(w.try_find("media-viewer").is_none());
    });
}

#[gpui_kit::test]
fn only_a_press_on_the_empty_area_closes(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| {
        let picture = w.find("attachment-preview-image").bounds().center();
        let outside = gpui_kit::point(px(200.), px(40.));
        w.click("media-name", app);
        assert!(w.has_active_dialog(app));
        // A drag that ends on the picture does not close it.
        w.drag(outside, picture, app);
        assert!(w.has_active_dialog(app));
        w.drag(outside, outside, app);
        assert!(!w.has_active_dialog(app));
    });
}

#[gpui_kit::test]
fn the_viewer_closes_when_its_picture_leaves_the_draft(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |_, app| {
        fixture.workspace.update(app, |ws, cx| {
            ws.attached_files.clear();
            ws.attachment_origins.clear();
            cx.notify();
        });
    });
    frame(cx, &fixture, |w, app| assert!(!w.has_active_dialog(app)));
}

#[gpui_kit::test]
fn the_menu_copies_the_picture_and_its_path(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| {
        w.right_click("attachment-preview-image", app)
    });
    let labels = |w: &mut Window| {
        [
            "Copy full path",
            "Copy relative path",
            "Save image",
            "Copy image",
            "Copy file",
        ]
        .map(|label| w.try_find_by_label(label).is_some())
    };
    frame(cx, &fixture, |w, app| {
        assert_eq!(labels(w), [true; 5]);
        app.write_to_clipboard(ClipboardItem::new_string(String::new()));
        let at = w.find_by_label("Copy relative path").bounds().center();
        w.drag(at, at, app);
    });
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(Path::new("red.png").display().to_string())
    );
}

fn zoomed(window: &mut Window) -> String {
    window
        .find("media-zoom")
        .label()
        .unwrap_or_default()
        .to_owned()
}

#[gpui_kit::test]
fn a_picture_zooms_by_press_keys_and_wheel_and_arrows_pan_it(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    let width = std::cell::Cell::new(px(0.));
    frame(cx, &fixture, |w, app| {
        width.set(w.find("attachment-preview-image").bounds().size.width);
        assert_eq!(zoomed(w), "100% zoom");
        w.click("attachment-preview-image", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(zoomed(w), "200% zoom");
        assert!(w.find("attachment-preview-image").bounds().size.width > width.get());
        // Wider than the room now: arrows scroll, not leave.
        w.press("right", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(label(w), "red.png (1/2)");
        w.press("0", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(zoomed(w), "100% zoom");
        w.press("+", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(zoomed(w), "150% zoom");
        w.press("-", app);
    });
    frame(cx, &fixture, |w, app| {
        assert_eq!(zoomed(w), "100% zoom");
        w.change_modifiers(gpui_kit::Modifiers::control(), app);
        w.scroll(
            "attachment-preview-image",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(100.))),
            app,
        );
    });
    frame(cx, &fixture, |w, app| {
        assert_ne!(zoomed(w), "100% zoom");
        w.press("escape", app);
    });
    frame(cx, &fixture, |w, app| assert!(!w.has_active_dialog(app)));
}

fn files(cx: &mut TestAppContext, fixture: &Fixture) -> Vec<String> {
    fixture
        .workspace
        .read_with(cx, |ws, _| ws.attached_files.clone())
}

fn stroke(window: &mut Window, app: &mut App) {
    let middle = window.find("attachment-preview-image").bounds().center();
    window.drag(
        middle - gpui_kit::point(px(80.), px(20.)),
        middle + gpui_kit::point(px(80.), px(20.)),
        app,
    );
}

#[gpui_kit::test]
fn a_drawing_replaces_the_draft_picture_and_keeps_the_file(cx: &mut TestAppContext) {
    let fixture = open(cx);
    let red = fixture.checkout.join("red.png");
    let original = std::fs::read(&red).unwrap();
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| w.click("media-draw", app));
    frame(cx, &fixture, |w, app| {
        assert!(w.try_find("close-attachment-preview").is_none());
        stroke(w, app);
    });
    // Neither the arrows nor the empty area leave a drawing.
    frame(cx, &fixture, |w, app| {
        w.press("right", app);
        let outside = gpui_kit::point(px(200.), px(40.));
        w.drag(outside, outside, app);
    });
    frame(cx, &fixture, |w, app| {
        assert!(w.has_active_dialog(app));
        w.press("escape", app);
    });
    frame(cx, &fixture, |w, app| {
        assert!(w.find("media-draw-question").visible());
        w.click("media-draw-keep", app);
    });
    // Closing the window asks about it too.
    frame(cx, &fixture, |w, app| {
        let allowed = fixture.workspace.update(app, |ws, cx| ws.may_close(w, cx));
        assert!(!allowed);
    });
    frame(cx, &fixture, |w, app| {
        w.click("media-draw-keep", app);
    });
    // A label, then the arrow tool and Undo takes the arrow away again.
    frame(cx, &fixture, |w, app| w.press("t", app));
    frame(cx, &fixture, |w, app| {
        let at = w.find("attachment-preview-image").bounds().origin;
        let at = at + gpui_kit::point(px(30.), px(30.));
        w.drag(at, at, app);
    });
    frame(cx, &fixture, |w, app| {
        assert!(w.find("media-text-label").visible());
        w.input("Look", app);
    });
    frame(cx, &fixture, |w, app| w.press("enter", app));
    frame(cx, &fixture, |w, app| {
        assert!(w.try_find("media-text-label").is_none());
        w.press("a", app);
    });
    frame(cx, &fixture, stroke);
    frame(cx, &fixture, |w, app| w.click("media-draw-undo", app));
    frame(cx, &fixture, |w, app| w.click("media-draw-done", app));
    frame(cx, &fixture, |w, app| {
        assert!(w.has_active_dialog(app));
        assert!(w.find("close-attachment-preview").visible());
        assert_eq!(label(w), "red.png (1/2)");
    });
    let after = files(cx, &fixture);
    assert_eq!(after.len(), 3);
    assert_ne!(after[0], "red.png");
    assert_eq!(std::fs::read(&red).unwrap(), original);
    let drawn = fixture.checkout.join(&after[0]);
    assert!(drawn.starts_with(crate::attachment_preview::pasted_root()));
    let drawn_picture = image::open(&drawn).unwrap().into_rgb8();
    assert_eq!(drawn_picture.dimensions(), (600, 300));
    assert_ne!(
        drawn_picture,
        image::load_from_memory(&original).unwrap().into_rgb8()
    );
    std::fs::remove_dir_all(drawn.parent().unwrap()).unwrap();
}

#[gpui_kit::test]
fn a_drawing_is_dropped_only_after_asking(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| w.click("media-draw", app));
    frame(cx, &fixture, stroke);
    frame(cx, &fixture, |w, app| w.click("media-draw-cancel", app));
    frame(cx, &fixture, |w, app| w.click("media-draw-discard", app));
    frame(cx, &fixture, |w, app| {
        assert!(w.try_find("media-draw-cancel").is_none());
        w.click("media-draw", app);
    });
    // With nothing drawn, Escape only leaves the drawing.
    frame(cx, &fixture, |w, app| w.press("escape", app));
    frame(cx, &fixture, |w, app| {
        assert!(w.find("media-draw").visible());
        w.press("escape", app);
    });
    frame(cx, &fixture, |w, app| assert!(!w.has_active_dialog(app)));
    assert_eq!(files(cx, &fixture)[0], "red.png");
}

/// With a message still on its way, closing and quitting ask. The question lies over the viewer.
#[gpui_kit::test]
fn a_question_opened_over_the_viewer_can_be_answered(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    fixture.workspace.update(cx, |ws, _| {
        let thread = ws.open.as_ref().unwrap().thread.id.clone();
        ws.sending_draft.insert(thread);
    });
    let asks: [fn(&mut Workspace, &mut Window, &mut Context<Workspace>); 2] = [
        |ws, w, cx| assert!(!ws.may_close(w, cx)),
        Workspace::quit_when_safe,
    ];
    for ask in asks {
        frame(cx, &fixture, |w, app| {
            fixture.workspace.update(app, |ws, cx| ask(ws, w, cx));
        });
        // Nothing below the question takes a press.
        frame(cx, &fixture, |w, app| {
            w.click("close-attachment-preview", app)
        });
        frame(cx, &fixture, |w, app| w.click("media-draw", app));
        frame(cx, &fixture, |w, app| {
            assert!(w.try_find("media-draw-cancel").is_none());
            w.click("cancel", app);
        });
        frame(cx, &fixture, |w, _| {
            assert!(w.try_find("cancel").is_none());
            assert!(w.find("media-viewer").visible());
        });
    }
    frame(cx, &fixture, |w, app| {
        w.click("close-attachment-preview", app)
    });
    frame(cx, &fixture, |w, app| {
        assert!(!w.has_active_dialog(app));
        assert!(w.try_find("media-viewer").is_none());
    });
}

#[gpui_kit::test]
fn keep_drawing_keeps_the_label_being_typed(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| w.click("media-draw", app));
    frame(cx, &fixture, |w, app| w.press("t", app));
    frame(cx, &fixture, |w, app| {
        let at = w.find("attachment-preview-image").bounds().origin;
        let at = at + gpui_kit::point(px(30.), px(30.));
        w.drag(at, at, app);
    });
    frame(cx, &fixture, |w, app| w.input("Look", app));
    // Escape answers the question as the button does.
    let answers: [fn(&mut Window, &mut App); 2] = [
        |w, app| w.click("media-draw-keep", app),
        |w, app| w.press("escape", app),
    ];
    for answer in answers {
        frame(cx, &fixture, |w, app| {
            let allowed = fixture.workspace.update(app, |ws, cx| ws.may_close(w, cx));
            assert!(!allowed);
        });
        frame(cx, &fixture, answer);
        frame(cx, &fixture, |w, _| {
            assert!(w.try_find("media-draw-question").is_none());
            assert!(w.find("media-text-label").visible());
        });
    }
}

/// The clipboard must not get back what a drawing covered.
#[gpui_kit::test]
fn a_drawn_snapshot_is_copied_with_the_drawing(cx: &mut TestAppContext) {
    let fixture = open(cx);
    fixture.workspace.update(cx, |ws, _| {
        let origin = ws.attachment_origins.get_mut("red.png").unwrap();
        origin.snap = Some(Arc::new(perihelion_engine::snapshots::SnapShotSource {
            app_name: "Notes".into(),
            window_title: "Secrets".into(),
            captured_at: 0,
            app_identifier: None,
            app_icon: None,
            accessibility: None,
        }));
    });
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| w.click("media-draw", app));
    frame(cx, &fixture, stroke);
    frame(cx, &fixture, |w, app| w.click("media-draw-done", app));
    frame(cx, &fixture, |w, app| w.click("snapshot-copy-viewer", app));
    let drawn = fixture.checkout.join(&files(cx, &fixture)[0]);
    let copied = match cx.read_from_clipboard().unwrap().entries().first() {
        Some(gpui_kit::ClipboardEntry::Image(image)) => image.bytes.clone(),
        other => panic!("not a picture: {other:?}"),
    };
    assert_eq!(copied, std::fs::read(&drawn).unwrap());
    std::fs::remove_dir_all(drawn.parent().unwrap()).unwrap();
}

#[gpui_kit::test]
fn enter_at_the_discard_question_saves_nothing(cx: &mut TestAppContext) {
    let fixture = open(cx);
    frame(cx, &fixture, |w, app| w.click("preview-attachment-0", app));
    frame(cx, &fixture, |w, app| w.click("media-draw", app));
    frame(cx, &fixture, stroke);
    frame(cx, &fixture, |w, app| w.press("escape", app));
    frame(cx, &fixture, |w, app| w.press("enter", app));
    frame(cx, &fixture, |w, _| {
        assert!(w.find("media-draw-question").visible());
    });
    assert_eq!(files(cx, &fixture)[0], "red.png");
}

/// Silent: Play is shown and never pressed.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn a_video_plays_from_a_private_copy_that_add_to_chat_keeps(cx: &mut TestAppContext) {
    use perihelion_core::{
        Item, ItemKind, ItemStatus, SENT_ATTACHMENTS_DETAIL_KEY, SentAttachment, SentAttachments,
    };
    use std::os::unix::fs::PermissionsExt as _;

    const CLIP: &[u8] = include_bytes!("../../preview_view/native/tests/fixtures/color.mp4");
    let fixture = open(cx);
    let checkout = fixture.checkout.clone();
    std::fs::write(checkout.join("clip.mp4"), CLIP).unwrap();
    let shown = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update(|app| {
            let ws = fixture.workspace.read(app);
            let viewer = ws.attachment_previews.media_viewer()?;
            viewer.read(app).video_path()
        })
    };

    // Sent: the file is read through its locator, never by the path of the chat.
    let id = ItemId::generate();
    let locator =
        crate::attachment_preview::PickedAttachment::local(&checkout.join("clip.mp4"), &checkout)
            .and_then(|picked| crate::attachment_preview::record_attachment(&picked, &checkout));
    cx.update(|app| {
        fixture.workspace.update(app, |ws, cx| {
            let thread = ws.open.as_ref().unwrap().thread.id.clone();
            let detail = serde_json::json!({
                (SENT_ATTACHMENTS_DETAIL_KEY): SentAttachments {
                    thread_id: thread.clone(),
                    message_id: id.clone(),
                    entries: vec![SentAttachment {
                        name: "clip.mp4".into(),
                        locator,
                        captured: None,
                    }],
                    more: 0,
                }
            });
            ws.engine
                .store()
                .insert_item(&Item {
                    id: id.clone(),
                    thread_id: thread,
                    run_id: None,
                    run_ordinal: 0,
                    session_id: None,
                    kind: ItemKind::UserMessage,
                    text: "Video fixture".into(),
                    status: ItemStatus::Completed,
                    detail: Some(detail),
                    run_status: None,
                    created_at: 1,
                })
                .unwrap();
            ws.reload_open_thread();
            cx.notify();
        })
    });
    frame(cx, &fixture, |w, app| {
        w.click(SharedString::from(format!("sent-attachment-{id}-0")), app)
    });
    let copy = shown(cx).expect("the video is read");
    assert_ne!(copy, checkout.join("clip.mp4"));
    assert_eq!(std::fs::read(&copy).unwrap(), CLIP);
    let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    frame(cx, &fixture, |w, _| {
        assert!(w.find("media-video").visible());
        assert!(w.find("media-play-video").visible());
        assert!(w.try_find("media-draw").is_none());
    });
    frame(cx, &fixture, |w, app| w.press("escape", app));
    frame(cx, &fixture, |_, _| {});
    assert!(!copy.exists(), "closing removes the copy");

    frame(cx, &fixture, |w, app| {
        w.click(SharedString::from(format!("sent-attachment-{id}-0")), app)
    });
    let copy = shown(cx).expect("the video is read again");
    frame(cx, &fixture, |w, app| w.click("media-add-to-chat", app));
    frame(cx, &fixture, |w, app| w.press("escape", app));
    frame(cx, &fixture, |_, _| {});
    assert!(files(cx, &fixture).iter().any(|f| f.ends_with("clip.mp4")));
    assert_eq!(std::fs::read(&copy).unwrap(), CLIP);

    // In the draft it is read the same way, and can't be drawn on.
    frame(cx, &fixture, |w, app| w.click("preview-attachment-3", app));
    let drafted = shown(cx).expect("the draft's video is read");
    assert_ne!(drafted, copy);
    frame(cx, &fixture, |w, app| {
        assert!(w.find("media-play-video").visible());
        assert!(w.try_find("media-draw").is_none());
        assert!(w.try_find("media-add-to-chat").is_none());
        w.press("escape", app);
    });
    std::fs::remove_file(copy).unwrap();
}

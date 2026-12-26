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
    pub(super) thread: ThreadId,
    pub(super) engine: Engine,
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
        thread,
        engine,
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

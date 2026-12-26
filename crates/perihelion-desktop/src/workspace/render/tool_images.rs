//! The pictures a tool call returned, under its row as T3 Code shows them: a
//! click opens one larger, where it can be saved.

use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::{ObjectFit, StyledImage as _, Task, img};
use image::ImageFormat;
use perihelion_core::assistant_image::{TOOL_IMAGES, TOOL_IMAGES_KEY, ToolImage};

use super::transcript_actions::TraceLine;
use super::*;
use crate::attachment_preview::{Picture, VIEW_EDGE, picture_of};

/// How tall a picture is in the chat, and the pixels it is decoded to.
const ROW_HEIGHT: f32 = 256.;
const ROW_EDGE: u32 = 768;

/// One picture, read from the store and decoded off the UI thread.
struct Shown {
    /// `None` while it loads.
    picture: Option<Result<(Picture, ToolImage), &'static str>>,
    _load: Task<()>,
}

impl Shown {
    fn new(
        engine: Engine,
        item: ItemId,
        ix: usize,
        edge: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release_in(window, |this, window, _| {
            if let Some(Ok((picture, _))) = &this.picture {
                let _ = window.drop_image(picture.frame.clone());
            }
        })
        .detach();
        let load = cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let gone = "Image preview unavailable";
                    let image = engine.store().tool_image(&item, ix).ok().flatten();
                    let image = image.ok_or(gone)?;
                    let format = ImageFormat::from_mime_type(&image.mime).ok_or(gone)?;
                    let picture = picture_of(image.bytes.to_vec(), format, edge)?;
                    Ok((picture, image))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.picture = Some(read);
                cx.notify();
            });
        });
        Self {
            picture: None,
            _load: load,
        }
    }
}

impl Render for Shown {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.picture {
            Some(Ok((picture, _))) => img(Arc::clone(&picture.frame))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            Some(Err(message)) => div().text_xs().child(*message).into_any_element(),
            None => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Loading output…")
                .into_any_element(),
        }
    }
}

/// The names of the pictures kept for the call of `item`; a name changes with
/// its picture.
fn named(item: &Item) -> Vec<&str> {
    let names = item
        .detail
        .as_ref()
        .and_then(|d| d[TOOL_IMAGES_KEY].as_array());
    let names = names.into_iter().flatten().take(TOOL_IMAGES);
    names
        .map(|name| name.as_str().unwrap_or_default())
        .collect()
}

/// Saves the picture where the user says; `workspace` tells why it could not.
fn save(image: ToolImage, workspace: WeakEntity<Workspace>, cx: &mut App) {
    let extension = match image.mime.as_str() {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let downloads = home.map(|home| home.join("Downloads"));
    let folder = downloads
        .filter(|folder| folder.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let chosen = cx.prompt_for_new_path(&folder, Some(&format!("image.{extension}")));
    cx.spawn(async move |cx| {
        let written = match chosen.await {
            Ok(Ok(Some(target))) => cx
                .background_spawn(async move { std::fs::write(target, &image.bytes) })
                .await
                .map_err(|error| error.to_string()),
            Ok(Err(error)) => Err(error.to_string()),
            _ => return,
        };
        if let Err(error) = written {
            let _ = workspace.update(cx, |this, cx| {
                this.fail("Couldn't save the image", error);
                cx.notify();
            });
        }
    })
    .detach();
}

/// The picture at full view size, with the way to save it.
fn open(
    engine: Engine,
    item: ItemId,
    ix: usize,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let shown = cx.new(|cx| Shown::new(engine, item, ix, VIEW_EDGE, window, cx));
    window.open_dialog(cx, move |dialog, window, _| {
        let size = window.viewport_size();
        let width = (size.width - px(64.)).clamp(px(280.), px(860.));
        let height = (size.height - px(188.)).clamp(px(122.), px(570.));
        let (save_from, workspace) = (shown.clone(), workspace.clone());
        dialog
            .title("Tool output image")
            .w(width)
            .child(div().h(height).w_full().child(shown.clone()))
            .footer(
                Button::new("save-tool-image")
                    .outline()
                    .small()
                    .icon(IconName::Download)
                    .label("Save image…")
                    .on_click(move |_, _, cx| {
                        let image = match &save_from.read(cx).picture {
                            Some(Ok((_, image))) => image.clone(),
                            _ => return,
                        };
                        save(image, workspace.clone(), cx);
                    }),
            )
    });
}

impl Workspace {
    /// A tool step: one line, or one that opens onto the pictures it returned.
    pub(super) fn render_tool_step(
        &self,
        line: TraceLine,
        item: &Item,
        expanded: bool,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pictures = named(item);
        if pictures.is_empty() {
            return line.plain(cx);
        }
        let head = line.head(
            SharedString::from(format!("tool-{}", item.id)),
            expanded,
            toggle,
            cx,
        );
        let rows: Vec<AnyElement> = pictures
            .into_iter()
            .take(if expanded { TOOL_IMAGES } else { 0 })
            .enumerate()
            .map(|(ix, name)| {
                let key = SharedString::from(format!("tool-image-{}-{ix}", item.id));
                let (engine, id) = (self.engine.clone(), item.id.clone());
                let read = SharedString::from(format!("{key}-{name}"));
                let shown = window.use_keyed_state(read, cx, move |window, cx| {
                    Shown::new(engine, id, ix, ROW_EDGE, window, cx)
                });
                let (engine, id) = (self.engine.clone(), item.id.clone());
                let workspace = cx.weak_entity();
                Button::new(key)
                    .ghost()
                    .accessibility_label("Tool output image")
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .max_w(px(420.))
                    .p_0()
                    .rounded(cx.theme().radius)
                    .bg(theme::palette(cx).inset)
                    .child(shown)
                    .on_click(move |_, window, cx| {
                        let (engine, id) = (engine.clone(), id.clone());
                        open(engine, id, ix, workspace.clone(), window, cx)
                    })
                    .into_any_element()
            })
            .collect();
        v_flex()
            .gap_1p5()
            .child(head)
            .children((!rows.is_empty()).then(|| v_flex().ml(px(28.)).gap_1p5().children(rows)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_acp::{AgentEvent, ToolKind, ToolStatus};
    use perihelion_engine::Isolation;

    #[gpui_kit::test]
    fn a_tool_steps_picture_opens_larger_and_can_be_saved(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Pictures", Isolation::ProjectRoot)
            .unwrap();
        let offline = engine
            .workspace_agents()
            .into_iter()
            .find(|a| a.id == "perihelion-demo")
            .unwrap();
        let plan = engine
            .begin_turn(&thread.id, &offline, "Draw", false)
            .unwrap();
        let mut recorder = engine.recorder(&plan);
        recorder.prompt_dispatched("native");
        recorder.apply(&AgentEvent::ToolCall {
            session_id: "native".into(),
            tool_call_id: "draw".into(),
            title: "Image generation".into(),
            kind: ToolKind::Other,
            status: ToolStatus::InProgress,
            raw_input: serde_json::Value::Null,
            locations: Vec::new(),
        });
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let changed = recorder.apply(&AgentEvent::ToolImages {
            session_id: "native".into(),
            tool_call_id: "draw".into(),
            images: vec![ToolImage {
                mime: "image/png".into(),
                bytes: png.into_inner().into(),
            }],
        });
        let item = changed[0].item.id.clone();
        recorder.apply(&AgentEvent::PromptFinished {
            session_id: "native".into(),
            stop_reason: "end_turn".into(),
        });

        cx.update(|app| {
            gpui_kit::init(app);
            crate::workspace::init(app);
        });
        let mut view = None;
        let window = cx.open_window(size(px(1240.), px(820.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let step = SharedString::from(format!("tool-{item}"));
        let picture = SharedString::from(format!("tool-image-{item}-0"));
        let frame = |cx: &mut TestAppContext, act: &dyn Fn(&mut Window, &mut App)| {
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
        };
        frame(cx, &|w, app| {
            assert!(w.try_find(picture.clone()).is_none(), "shut until asked");
            w.click(step.clone(), app);
        });
        frame(cx, &|w, app| w.click(picture.clone(), app));
        frame(cx, &|w, app| w.click("save-tool-image", app));
        let nowhere = folder.path().join("missing/image.png");
        cx.simulate_new_path_selection(|_| Some(nowhere.clone()));
        cx.run_until_parked();
        let view = view.unwrap();
        let notice = cx.update(|app| view.read(app).notice.clone().unwrap_or_default());
        assert!(notice.starts_with("Couldn't save the image: "), "{notice}");
    }
}

//! Local previews for attachments that are still in the editor. This module
//! never uploads data, changes the message, or starts a turn.
use super::*;
use crate::attachment_preview::{
    Picture, PreviewResult, THUMB_EDGE, VIEW_EDGE, file_size, image_format, read_picture,
};
use gpui_kit::{
    ObjectFit, StyledImage as _, Task,
    base::TestSupportExt as _,
    component::{WindowExt as _, dialog::DialogId},
};
use std::cell::{Cell, RefCell};
use std::path::Path;

const THUMB_LIMIT: usize = 12;

#[derive(Default)]
pub(super) struct DraftAttachmentPreviews {
    scope: Option<(ThreadId, Vec<String>)>,
    thumbnails: HashMap<String, PreviewResult<Picture>>,
    thumbnail_load: Option<Task<()>>,
    viewer: Option<ActiveViewer>,
}

enum FullPreview {
    Picture(Picture),
    File { bytes: u64 },
    Error(&'static str),
}

struct ViewerState {
    closed: Cell<bool>,
    content: RefCell<Option<FullPreview>>,
}

struct ActiveViewer {
    thread: ThreadId,
    file: String,
    id: DialogId,
    state: Rc<ViewerState>,
    _load: Task<()>,
}

fn file_name(file: &str) -> String {
    Path::new(file)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(file)
        .to_owned()
}

fn size_label(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

impl Workspace {
    pub(super) fn sync_attachment_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.open.as_ref().filter(|_| self.panel == Panel::Chat);
        let previews = &mut self.attachment_previews;
        if previews.viewer.as_ref().is_some_and(|viewer| {
            viewer.state.closed.get()
                || chat.is_none_or(|open| open.thread.id != viewer.thread)
                || !self.attached_files.contains(&viewer.file)
        }) && let Some(viewer) = previews.viewer.take()
        {
            let was_open = !viewer.state.closed.replace(true);
            if let Some(FullPreview::Picture(picture)) = viewer.state.content.borrow_mut().take() {
                let _ = window.drop_image(picture.frame);
            }
            if was_open {
                let id = viewer.id;
                window.defer(cx, move |window, cx| window.close_dialog_by_id(id, cx));
            }
        }

        let scope = chat.map(|open| {
            (
                open.thread.id.clone(),
                self.attached_files
                    .iter()
                    .filter(|file| image_format(Path::new(file)).is_some())
                    .take(THUMB_LIMIT)
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        });
        if previews.scope == scope {
            return;
        }
        let same_thread = previews
            .scope
            .as_ref()
            .zip(scope.as_ref())
            .is_some_and(|(old, new)| old.0 == new.0);
        previews.thumbnail_load = None;
        previews.thumbnails.retain(|file, result| {
            let keep = same_thread
                && scope
                    .as_ref()
                    .is_some_and(|(_, files)| files.contains(file));
            if !keep && let Ok(picture) = result {
                let _ = window.drop_image(picture.frame.clone());
            }
            keep
        });
        previews.scope = scope.clone();
        let (Some(open), Some(scope)) = (chat, scope) else {
            return;
        };
        let workdir = open.workdir.clone();
        let missing: Vec<_> = scope
            .1
            .iter()
            .filter(|file| !previews.thumbnails.contains_key(*file))
            .cloned()
            .collect();
        if missing.is_empty() {
            return;
        }
        previews.thumbnail_load = Some(cx.spawn(async move |this, cx| {
            for file in missing {
                let path = workdir.join(&file);
                let result = cx
                    .background_spawn(async move { read_picture(&path, THUMB_EDGE) })
                    .await;
                let applied = this.update(cx, |this, cx| {
                    let previews = &mut this.attachment_previews;
                    if previews.scope.as_ref() != Some(&scope) {
                        return false;
                    }
                    previews.thumbnails.insert(file, result);
                    cx.notify();
                    true
                });
                if !applied.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    pub(super) fn render_pending_attachments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.attached_files.is_empty() {
            return None;
        }
        let palette = theme::palette(cx);
        Some(
            h_flex()
                .id("pending-attachments")
                .max_h(px(156.))
                .overflow_y_scroll()
                .flex_wrap()
                .gap_2()
                .children(self.attached_files.iter().enumerate().map(|(ix, file)| {
                    let name = file_name(file);
                    let path = file.clone();
                    let to_remove = file.clone();
                    let thumb = self.attachment_previews.thumbnails.get(file);
                    let mut preview =
                        Button::new(SharedString::from(format!("preview-attachment-{ix}")))
                            .ghost()
                            .small()
                            .min_w_0()
                            .max_w(px(164.))
                            .accessibility_label(format!("Preview {name}"))
                            .tooltip(match thumb {
                                Some(Err(message)) => format!("{name}: {message}"),
                                _ => format!("Preview {name}"),
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_attachment_preview(&path, window, cx)
                            }));
                    if let Some(Ok(picture)) = thumb {
                        preview = preview.h(px(62.)).px_1().child(
                            img(picture.frame.clone())
                                .w(px(56.))
                                .h(px(50.))
                                .rounded(cx.theme().radius)
                                .object_fit(ObjectFit::Contain),
                        );
                    } else {
                        preview = preview.icon(if image_format(Path::new(file)).is_some() {
                            IconName::Image
                        } else {
                            IconName::FileText
                        });
                    }
                    preview =
                        preview.child(div().min_w_0().truncate().text_xs().child(name.clone()));
                    h_flex()
                        .min_w_0()
                        .gap_0p5()
                        .pr_0p5()
                        .rounded(cx.theme().radius)
                        .bg(palette.inset)
                        .child(preview)
                        .child(
                            Button::new(SharedString::from(format!("detach-{ix}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .accessibility_label(format!("Remove {name}"))
                                .tooltip(format!("Remove {name}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.attached_files.retain(|file| file != &to_remove);
                                    cx.notify();
                                })),
                        )
                }))
                .into_any_element(),
        )
    }

    fn open_attachment_preview(&mut self, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_attachment_previews(window, cx);
        let Some(open) = &self.open else { return };
        if self.attachment_previews.viewer.is_some()
            || !self.attached_files.iter().any(|attached| attached == file)
        {
            return;
        }
        let path = open.workdir.join(file);
        let thread = open.thread.id.clone();
        let name = file_name(file);
        let state = Rc::new(ViewerState {
            closed: Cell::new(false),
            content: RefCell::new(None),
        });
        let view = state.clone();
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let size = window.viewport_size();
            let width = (size.width - px(64.)).clamp(px(280.), px(860.));
            let height = (size.height - px(188.)).clamp(px(122.), px(570.));
            let content = match &*view.content.borrow() {
                Some(FullPreview::Picture(picture)) => v_flex().gap_1()
                    .child(div().id("attachment-preview-image").test_support().bg(theme::palette(cx).inset)
                        .rounded(cx.theme().radius).w_full().h(height).child(
                            img(picture.frame.clone()).size_full().object_fit(ObjectFit::Contain)))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground)
                        .child(format!("{} × {} px", picture.width, picture.height)))
                    .into_any_element(),
                Some(FullPreview::File { bytes }) => v_flex().id("attachment-preview-file").test_support().gap_1()
                    .child(div().text_sm().child(format!("Local file · {}", size_label(*bytes))))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground)
                        .child("This file can be attached. A preview of its contents isn't available here yet."))
                    .into_any_element(),
                Some(FullPreview::Error(error)) => div().id("attachment-preview-error").test_support()
                    .text_sm().child(*error).into_any_element(),
                None => div().text_sm().child("Loading local preview…").into_any_element(),
            };
            let close = view.clone();
            let dismiss = view.clone();
            dialog.title(name.clone()).w(width).child(content).on_close(move |_, window, _| {
                close.closed.set(true);
                window.refresh();
            }).footer(
                Button::new("close-attachment-preview").outline().small().label("Close preview")
                    .on_click(move |_, window, cx| {
                        dismiss.closed.set(true);
                        window.close_dialog(cx);
                        window.refresh();
                    })
            )
        });
        let update = state.clone();
        let load = cx.spawn_in(window, async move |_, cx| {
            let result = cx
                .background_spawn(async move {
                    if image_format(&path).is_some() {
                        read_picture(&path, VIEW_EDGE).map(FullPreview::Picture)
                    } else {
                        file_size(&path).map(|bytes| FullPreview::File { bytes })
                    }
                    .unwrap_or_else(FullPreview::Error)
                })
                .await;
            if !update.closed.get() {
                *update.content.borrow_mut() = Some(result);
                let _ = cx.update(|window, _| window.refresh());
            }
        });
        self.attachment_previews.viewer = Some(ActiveViewer {
            thread,
            file: file.to_owned(),
            id,
            state,
            _load: load,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        ClipboardItem, ExternalPaths, FileDropEvent, Image, ImageFormat, PlatformInput,
        base::Root,
        size,
        test::{TestQueryExt as _, TestWindowExt as _},
    };

    #[gpui_kit::test]
    fn previews_picked_pasted_and_dropped_files_without_sending(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let picture = root.join("preview screenshot.png");
        let plain = root.join("notes.txt");
        let broken = root.join("broken.png");
        image::RgbImage::from_pixel(42, 21, image::Rgb([24, 56, 100]))
            .save(&picture)
            .unwrap();
        std::fs::write(&plain, "only synthetic notes").unwrap();
        std::fs::write(&broken, "not an image").unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(&root).unwrap();
        let first = engine
            .create_thread(&project.id, "First", Isolation::ProjectRoot)
            .unwrap();
        let other = engine
            .create_thread(&project.id, "Other", Isolation::ProjectRoot)
            .unwrap();
        let cache = serde_json::to_string(&SessionConfig::default()).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &cache,
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(1300.), px(900.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = workspace.unwrap();
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| {
                this.open_thread(&first.id, w, cx);
                this.composer
                    .update(cx, |state, cx| state.set_value("Keep this draft", w, cx));
            });
            w.click("attach", app);
        })
        .unwrap();
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|_| Some(vec![picture.clone(), plain.clone()]));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find_by_label("Preview preview screenshot.png").visible());
            assert!(w.find_by_label("Remove preview screenshot.png").visible());
            assert_eq!(
                workspace.read(app).attached_files,
                ["preview screenshot.png", "notes.txt"]
            );
            assert!(
                workspace.read(app).attachment_previews.thumbnails["preview screenshot.png"]
                    .is_ok()
            );
            w.click("preview-attachment-0", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-image").visible());
            w.press("escape", app);
            assert!(!w.has_active_dialog(app));
            // This also proves the dialog did not change the draft or queue.
            assert_eq!(
                workspace.read(app).current_draft(app).text,
                "Keep this draft"
            );
            w.click("preview-attachment-1", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-file").visible());
            w.click("close-attachment-preview", app);
            let pos = w.find("attach").bounds().center();
            let paths = ExternalPaths(vec![broken.clone()].into());
            let _ = w.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Entered {
                    position: pos,
                    paths,
                }),
                app,
            );
            let _ = w.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Submit { position: pos }),
                app,
            );
            w.render_frame(app);
            assert!(
                workspace
                    .read(app)
                    .attached_files
                    .contains(&"broken.png".into())
            );
            w.click("preview-attachment-2", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-error").visible());
            w.click("close-attachment-preview", app);
            w.click("detach-2", app);
            assert!(
                !workspace
                    .read(app)
                    .attached_files
                    .contains(&"broken.png".into())
            );
            let clip = Image::from_bytes(ImageFormat::Png, std::fs::read(&picture).unwrap());
            app.write_to_clipboard(ClipboardItem::new_image(&clip));
            workspace.update(app, |this, cx| {
                this.composer.update(cx, |state, cx| state.focus(w, cx))
            });
            w.press(
                if cfg!(target_os = "macos") {
                    "cmd-v"
                } else {
                    "ctrl-v"
                },
                app,
            );
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            let pasted = workspace.read(app).attached_files[2].clone();
            assert!(
                Path::new(&pasted)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("pasted-")
            );
            assert!(workspace.read(app).attachment_previews.thumbnails[&pasted].is_ok());
            workspace.update(app, |this, cx| {
                this.open_thread(&other.id, w, cx);
                assert!(this.current_draft(cx).files.is_empty());
                this.open_thread(&first.id, w, cx);
                assert_eq!(this.current_draft(cx).text, "Keep this draft");
                assert!(this.attached_files.contains(&pasted));
            });
            w.render_frame(app);
            w.click("detach-2", app);
            assert_eq!(
                workspace.read(app).attached_files,
                ["preview screenshot.png", "notes.txt"]
            );
            assert!(engine.store().list_runs(&first.id).unwrap().is_empty());
            std::fs::remove_file(root.join(pasted)).unwrap();
        })
        .unwrap();
    }
}

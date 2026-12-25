//! "Choose project icon": an emoji, one or two letters in a colour, or a
//! picture copied into Perihelion's data folder.

use std::io::{BufReader, Cursor};
use std::path::Path;

use gpui_kit::component::WindowExt as _;
use image::{ImageFormat, ImageReader, Limits};
use perihelion_engine::ProjectIcon;

use super::*;
use crate::attachment_preview::image_format;

const MAX_SOURCE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_SOURCE_SIDE: u32 = 4_096;
/// Stored pictures are this square at most; tiles are drawn far smaller.
const ICON_EDGE: u32 = 128;

/// The tile colours' names, in the order `identity` draws them.
const COLORS: [&str; 18] = [
    "Gray", "Red", "Orange", "Amber", "Yellow", "Lime", "Green", "Emerald", "Teal", "Cyan", "Sky",
    "Blue", "Indigo", "Violet", "Purple", "Fuchsia", "Pink", "Rose",
];

/// Reads the picture at `path`, refusing big or foreign files, and returns it
/// scaled down and encoded as PNG.
fn icon_png(path: &Path) -> Result<Vec<u8>, &'static str> {
    const UNREADABLE: &str = "Couldn't read this image.";
    let format = image_format(path).ok_or("Choose a PNG, JPEG, WebP, GIF or BMP image.")?;
    let meta = std::fs::metadata(path).map_err(|_| UNREADABLE)?;
    if !meta.is_file() {
        return Err(UNREADABLE);
    }
    if meta.len() > MAX_SOURCE_BYTES {
        return Err("The image is too large (limit: 5 MB).");
    }
    let file = std::fs::File::open(path).map_err(|_| UNREADABLE)?;
    let mut reader = ImageReader::with_format(BufReader::new(file), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| "Couldn't read this image. It may be larger than 4096 pixels.")?;
    let mut png = Cursor::new(Vec::new());
    image
        .thumbnail(ICON_EDGE, ICON_EDGE)
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|_| UNREADABLE)?;
    Ok(png.into_inner())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Emoji,
    Monogram,
    Image,
}

struct IconEditor {
    owner: WeakEntity<Workspace>,
    project: ProjectId,
    tab: Tab,
    emoji: Entity<InputState>,
    letters: Entity<InputState>,
    color: Option<u8>,
    chosen: bool,
    error: Option<SharedString>,
}

impl IconEditor {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let icon = match self.tab {
            Tab::Emoji => ProjectIcon::Emoji(self.emoji.read(cx).value().to_string()),
            Tab::Monogram => ProjectIcon::Monogram {
                letters: self.letters.read(cx).value().to_string(),
                color: self.color,
            },
            Tab::Image => return,
        };
        self.apply(Some(icon), window, cx);
    }

    fn apply(&mut self, icon: Option<ProjectIcon>, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let saved = self.owner.update(cx, |owner, cx| {
            let saved = owner.engine.set_project_icon(&project, icon);
            owner.reload_projects();
            cx.notify();
            saved
        });
        match saved {
            Ok(Err(error)) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
            _ => window.close_dialog(cx),
        }
    }

    fn choose_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let png = cx.background_spawn(async move { icon_png(&path) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let project = this.project.clone();
                let saved = png.map_err(str::to_owned).and_then(|png| {
                    this.owner
                        .update(cx, |owner, cx| {
                            let saved = owner.engine.set_project_image(&project, &png);
                            owner.reload_projects();
                            cx.notify();
                            saved.map_err(|error| error.to_string())
                        })
                        .unwrap_or(Ok(()))
                });
                match saved {
                    Ok(()) => window.close_dialog(cx),
                    Err(error) => {
                        this.error = Some(error.into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn tab(
        &self,
        id: &'static str,
        label: &'static str,
        tab: Tab,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .label(label)
            .selected(self.tab == tab)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.tab = tab;
                this.error = None;
                cx.notify();
            }))
    }

    fn swatches(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let dark = cx.theme().is_dark();
        let swatch = |color: Option<u8>, name: &'static str, cx: &mut Context<Self>| {
            Button::new(SharedString::from(format!("icon-color-{name}")))
                .ghost()
                .xsmall()
                .selected(self.color == color)
                .accessibility_label(format!("{name} colour"))
                .tooltip(name)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.color = color;
                    cx.notify();
                }))
        };
        let automatic = swatch(None, "Automatic", cx).label("Auto");
        let colors: Vec<Button> = COLORS
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let dot = div()
                    .size(px(12.))
                    .rounded_full()
                    .bg(identity::swatch(ix, dark));
                swatch(Some(ix as u8), name, cx).child(dot)
            })
            .collect();
        h_flex()
            .flex_wrap()
            .gap_1()
            .child(automatic)
            .children(colors)
    }
}

impl Render for IconEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let hint = |text: &'static str| div().text_xs().text_color(muted).child(text);
        let body = match self.tab {
            Tab::Emoji => v_flex()
                .gap_1()
                .child(Input::new(&self.emoji).id("icon-emoji"))
                .child(hint("Paste any emoji.")),
            Tab::Monogram => v_flex()
                .gap_2()
                .child(Input::new(&self.letters).id("icon-letters"))
                .child(hint("One or two letters or numbers."))
                .child(self.swatches(cx)),
            Tab::Image => v_flex()
                .gap_1()
                .items_start()
                .child(
                    Button::new("icon-image")
                        .outline()
                        .label("Choose image…")
                        .on_click(cx.listener(|this, _, window, cx| this.choose_image(window, cx))),
                )
                .child(hint("PNG, JPEG, WebP, GIF or BMP, up to 5 MB.")),
        };
        v_flex()
            .gap_3()
            .child(hint("Choose an emoji, monogram, or image."))
            .child(
                h_flex()
                    .gap_1()
                    .child(self.tab("icon-tab-emoji", "Emoji", Tab::Emoji, cx))
                    .child(self.tab("icon-tab-monogram", "Monogram", Tab::Monogram, cx))
                    .child(self.tab("icon-tab-image", "Image", Tab::Image, cx)),
            )
            .child(body)
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_xs().text_color(cx.theme().danger).child(error)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .when(self.chosen, |row| {
                        row.child(
                            Button::new("icon-reset")
                                .ghost()
                                .label("Reset to default")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.apply(None, window, cx)),
                                ),
                        )
                        .child(div().flex_1())
                    })
                    .child(
                        Button::new("icon-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .when(self.tab != Tab::Image, |row| {
                        row.child(
                            Button::new("icon-save")
                                .primary()
                                .label("Save icon")
                                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                        )
                    }),
            )
    }
}

impl Workspace {
    /// The icon chosen for a project, if any.
    pub(super) fn project_icon(&self, project: &ProjectId) -> Option<&ProjectIcon> {
        let entry = self
            .projects
            .iter()
            .find(|entry| entry.project.id == *project)?;
        entry.meta.icon.as_ref()
    }

    pub(super) fn open_project_icon(
        &mut self,
        project: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let icon = self.project_icon(project).cloned();
        let (mut tab, mut emoji, mut letters, mut color) =
            (Tab::Emoji, String::new(), String::new(), None);
        let chosen = icon.is_some();
        match icon {
            Some(ProjectIcon::Emoji(value)) => emoji = value,
            Some(ProjectIcon::Monogram {
                letters: value,
                color: picked,
            }) => (tab, letters, color) = (Tab::Monogram, value, picked),
            Some(ProjectIcon::Image(_)) => tab = Tab::Image,
            None => {}
        }
        let mut input = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(value, window, cx);
                state
            })
        };
        let emoji = input(emoji, "Emoji", cx);
        let letters = input(letters, "Letters", cx);
        let owner = cx.entity().downgrade();
        let editor = cx.new(|_| IconEditor {
            owner,
            project: project.clone(),
            tab,
            emoji,
            letters,
            color,
            chosen,
            error: None,
        });
        window.open_dialog(cx, move |dialog, window, _| {
            dialog
                .title("Choose project icon")
                .w((window.viewport_size().width - px(42.)).clamp(px(268.), px(420.)))
                .child(editor.clone())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[test]
    fn only_small_pictures_become_icons() {
        let dir = tempfile::tempdir().unwrap();
        let picture = dir.path().join("logo.png");
        image::RgbImage::from_pixel(600, 300, image::Rgb([1, 2, 3]))
            .save(&picture)
            .unwrap();
        let png = icon_png(&picture).unwrap();
        let small = image::load_from_memory(&png).unwrap();
        assert_eq!((small.width(), small.height()), (128, 64));

        let text = dir.path().join("notes.svg");
        std::fs::write(&text, "<svg/>").unwrap();
        assert!(icon_png(&text).is_err());
        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, "not a picture").unwrap();
        assert!(icon_png(&fake).is_err());
        let big = dir.path().join("big.png");
        std::fs::write(&big, vec![0; MAX_SOURCE_BYTES as usize + 1]).unwrap();
        assert_eq!(icon_png(&big), Err("The image is too large (limit: 5 MB)."));
    }

    #[gpui_kit::test]
    fn a_monogram_is_saved_and_reset(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let project = owner.read_with(cx, |owner, _| owner.projects[0].project.id.clone());
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_project_icon(&project, window, cx)
            });
            window.render_frame(app);
            window.click("icon-tab-monogram", app);
            window.render_frame(app);
            window.click("icon-letters", app);
            window.press("q", app);
            window.render_frame(app);
            window.click("icon-save", app);
            window.render_frame(app);
            assert!(!window.has_active_dialog(app));
        })
        .unwrap();
        owner.read_with(cx, |owner, _| {
            assert_eq!(
                owner.project_icon(&project),
                Some(&ProjectIcon::Monogram {
                    letters: "q".into(),
                    color: None
                })
            );
        });
    }
}

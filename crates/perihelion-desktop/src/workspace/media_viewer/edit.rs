//! Drawing on a picture of the draft, as T3 Code's `ImageAnnotationOverlay.tsx`
//! (MIT). Nothing drawn goes without a question, and the picture's own file is
//! never written over.

use std::path::Path;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{LineCap, LineJoin, PathBuilder, PathStyle, StrokeOptions, Subscription};

use super::super::snapshot_card::PictureAt;
use super::draw::{self, Mark, Point, Segment, Shape};
use super::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Tool {
    Draw,
    Arrow,
    Text,
    Erase,
}

const TOOLS: [(Tool, &str, &str, &str); 4] = [
    (Tool::Draw, "d", "media-draw-freehand", "Draw freehand (D)"),
    (Tool::Arrow, "a", "media-draw-arrow", "Draw an arrow (A)"),
    (Tool::Text, "t", "media-draw-text", "Add a text label (T)"),
    (Tool::Erase, "e", "media-draw-erase", "Erase a stroke (E)"),
];
/// The width of the field a label is typed in.
const FIELD: f32 = 192.;

struct Label {
    /// Where it was asked for, and how tall it will be, in the picture's pixels.
    anchor: Point,
    size: f32,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub(super) struct Edit {
    pub(super) tool: Tool,
    /// 0 is the theme's colour, then those of [`draw::COLORS`].
    color: usize,
    pub(super) marks: Vec<Mark>,
    history: Vec<Vec<Mark>>,
    /// The stroke or arrow under the pointer.
    stroke: Option<Mark>,
    label: Option<Label>,
    /// Whether to discard is being asked.
    pub(super) asking: bool,
    saving: bool,
    failed: bool,
    /// The picture's own size.
    natural: Point,
}

fn rgb_of(color: gpui_kit::Hsla) -> u32 {
    let color = gpui_kit::Rgba::from(color);
    let byte = |channel: f32| (channel * 255.).round() as u32;
    byte(color.r) << 16 | byte(color.g) << 8 | byte(color.b)
}

fn label_run(text: &str, color: gpui_kit::Hsla, window: &Window) -> gpui_kit::TextRun {
    let mut run = window.text_style().to_run(text.len());
    run.font = gpui_kit::font("Helvetica Neue");
    run.font.weight = FontWeight::SEMIBOLD;
    run.color = color;
    run
}

/// The marks over a picture whose top left is `origin`, `scale` screen pixels
/// to one of its own.
fn paint_marks(
    marks: &[Mark],
    origin: gpui_kit::Point<Pixels>,
    scale: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let at = |p: Point| origin + point(px(p.0 * scale), px(p.1 * scale));
    for mark in marks {
        let color: gpui_kit::Hsla = gpui_kit::rgb(mark.color).into();
        let path = match &mark.shape {
            Shape::Free(points) => draw::stroke_path(points),
            Shape::Arrow(from, tip) => draw::arrow_path(*from, *tip, mark.width),
            Shape::Text {
                at: baseline,
                text,
                size,
                light,
                ..
            } => {
                let size = px(size * scale);
                let text = SharedString::from(text.clone());
                let (around, strength) = draw::outline(*light);
                let around = gpui_kit::Hsla::from(gpui_kit::rgb(around)).opacity(strength);
                let shape = |color| {
                    let run = label_run(&text, color, window);
                    window
                        .text_system()
                        .shape_line(text.clone(), size, &[run], None)
                };
                let (edge, fill) = (shape(around), shape(color));
                let height = fill.ascent + fill.descent;
                let start = at(*baseline) - point(px(0.), fill.ascent);
                let off = size / 14.;
                let zero = px(0.);
                for by in [
                    point(off, zero),
                    point(-off, zero),
                    point(zero, off),
                    point(zero, -off),
                    point(off, off),
                    point(-off, -off),
                    point(off, -off),
                    point(-off, off),
                ] {
                    let align = gpui_kit::TextAlign::Left;
                    let _ = edge.paint(start + by, height, align, None, window, cx);
                }
                let align = gpui_kit::TextAlign::Left;
                let _ = fill.paint(start, height, align, None, window, cx);
                continue;
            }
        };
        let mut builder = PathBuilder::stroke(px(mark.width * scale)).with_style(
            PathStyle::Stroke(StrokeOptions {
                line_width: mark.width * scale,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                miter_limit: 4.,
            }),
        );
        for segment in path {
            match segment {
                Segment::Move(p) => builder.move_to(at(p)),
                Segment::Line(p) => builder.line_to(at(p)),
                Segment::Quad { control, to } => builder.curve_to(at(to), at(control)),
            }
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    }
}

impl MediaViewer {
    pub(super) fn can_draw(&self) -> bool {
        self.items[self.index].draft.is_some() && !self.data && matches!(self.loaded, Some(Ok(_)))
    }

    pub(super) fn start_drawing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(loaded)) = &self.loaded else {
            return;
        };
        if !self.can_draw() {
            return;
        }
        self.edit = Some(Edit {
            tool: Tool::Draw,
            color: 0,
            marks: Vec::new(),
            history: Vec::new(),
            stroke: None,
            label: None,
            asking: false,
            saving: false,
            failed: false,
            natural: (loaded.picture.width as f32, loaded.picture.height as f32),
        });
        // A mark is put where the whole picture is seen.
        self.camera = Camera::default();
        self.drag = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Whether leaving now would lose something drawn.
    pub(in crate::workspace) fn unsaved(&self, cx: &App) -> bool {
        self.edit.as_ref().is_some_and(|edit| {
            edit.saving
                || edit.stroke.is_some()
                || !edit.marks.is_empty()
                || (edit.label.as_ref())
                    .is_some_and(|label| !label.input.read(cx).value().trim().is_empty())
        })
    }

    /// Puts the question whether to discard in front of the user.
    pub(in crate::workspace) fn ask_to_discard(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.edit {
            edit.asking = !edit.saving;
            cx.notify();
        }
    }

    /// Escape while drawing: the question, then the label, then the drawing.
    pub(super) fn step_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.edit else {
            return;
        };
        if edit.saving {
            return;
        }
        let mut typing = None;
        if edit.asking {
            edit.asking = false;
            typing = edit.label.as_ref().map(|label| label.input.clone());
        } else if edit.label.take().is_some() {
        } else if edit.marks.is_empty() {
            self.edit = None;
        } else {
            edit.asking = true;
        }
        match typing {
            Some(input) => input.update(cx, |input, cx| input.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
        cx.notify();
    }

    fn cancel_drawing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_label(window, cx);
        self.step_back(window, cx);
    }

    fn discard_drawing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn change(&mut self, marks: Vec<Mark>) {
        if let Some(edit) = &mut self.edit {
            edit.history.push(std::mem::replace(&mut edit.marks, marks));
            edit.failed = false;
        }
    }

    fn add(&mut self, mark: Mark) {
        if let Some(edit) = &self.edit {
            let mut marks = edit.marks.clone();
            marks.push(mark);
            self.change(marks);
        }
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.edit
            && !edit.saving
        {
            if edit.label.take().is_none()
                && let Some(marks) = edit.history.pop()
            {
                edit.marks = marks;
            }
            cx.notify();
        }
    }

    /// The colour being drawn with, and whether its labels want a light edge.
    fn ink(&self, color: usize, cx: &App) -> (u32, bool) {
        match color.checked_sub(1) {
            None => (rgb_of(cx.theme().primary), true),
            Some(ix) => (draw::COLORS[ix].1, draw::COLORS[ix].1 == 0),
        }
    }

    /// The label being typed, as it will lie on the picture.
    fn typed_label(&self, window: &Window, cx: &App) -> Option<Mark> {
        let edit = self.edit.as_ref()?;
        let label = edit.label.as_ref()?;
        let value = label.input.read(cx).value().to_string();
        let text = value.trim();
        if text.is_empty() {
            return None;
        }
        let run = label_run(text, gpui_kit::white(), window);
        let line = window.text_system().shape_line(
            SharedString::from(text.to_owned()),
            px(label.size),
            &[run],
            None,
        );
        let extent = (
            f32::from(line.width()),
            f32::from(line.ascent),
            f32::from(line.descent),
        );
        let (color, light) = self.ink(edit.color, cx);
        let shape = draw::place_label(label.anchor, text, label.size, extent, edit.natural, light);
        Some(Mark {
            shape,
            color,
            width: 0.,
        })
    }

    fn finish_label(&mut self, window: &Window, cx: &mut Context<Self>) {
        let mark = self.typed_label(window, cx);
        if let Some(edit) = &mut self.edit
            && edit.label.take().is_some()
        {
            if let Some(mark) = mark {
                self.add(mark);
            }
            cx.notify();
        }
    }

    fn select_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_label(window, cx);
        if let Some(edit) = &mut self.edit {
            edit.tool = tool;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Where `position` is on the picture, and its pixels per screen pixel.
    fn on_picture(&self, position: gpui_kit::Point<Pixels>) -> Option<(Point, f32)> {
        let natural = self.edit.as_ref()?.natural;
        let bounds = self.bounds.get();
        if bounds.size.width <= px(0.) {
            return None;
        }
        let scale = natural.0 / f32::from(bounds.size.width);
        let from = position - bounds.origin;
        Some((
            (f32::from(from.x) * scale, f32::from(from.y) * scale),
            scale,
        ))
    }

    pub(super) fn press_mark(
        &mut self,
        position: gpui_kit::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((at, scale)) = self.on_picture(position) else {
            return;
        };
        self.finish_label(window, cx);
        let Some(edit) = &self.edit else {
            return;
        };
        if edit.saving || edit.asking {
            return;
        }
        let (tool, color) = (edit.tool, self.ink(edit.color, cx).0);
        match tool {
            Tool::Erase => {
                if let Some(ix) = draw::hit(&edit.marks, at) {
                    let mut marks = edit.marks.clone();
                    marks.remove(ix);
                    self.change(marks);
                }
            }
            Tool::Text => self.open_label(at, draw::LABEL * scale, window, cx),
            Tool::Draw | Tool::Arrow => {
                let shape = if tool == Tool::Arrow {
                    Shape::Arrow(at, at)
                } else {
                    Shape::Free(vec![at])
                };
                if let Some(edit) = &mut self.edit {
                    edit.stroke = Some(Mark {
                        shape,
                        color,
                        width: draw::STROKE * scale,
                    });
                }
            }
        }
        cx.notify();
    }

    fn open_label(
        &mut self,
        anchor: Point,
        size: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Text label"));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.finish_label(window, cx);
                    window.focus(&this.focus, cx);
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            });
        input.update(cx, |input, cx| input.focus(window, cx));
        if let Some(edit) = &mut self.edit {
            edit.label = Some(Label {
                anchor,
                size,
                input,
                _subscription: subscription,
            });
        }
    }

    pub(super) fn drag_mark(&mut self, position: gpui_kit::Point<Pixels>, cx: &mut Context<Self>) {
        let Some((at, _)) = self.on_picture(position) else {
            return;
        };
        let Some(stroke) = self.edit.as_mut().and_then(|edit| edit.stroke.as_mut()) else {
            return;
        };
        match &mut stroke.shape {
            Shape::Free(points) => points.push(at),
            Shape::Arrow(_, to) => *to = at,
            Shape::Text { .. } => {}
        }
        cx.notify();
    }

    /// The stroke under the pointer as it would be kept, if it would be.
    fn kept_stroke(&self) -> Option<Mark> {
        let edit = self.edit.as_ref()?;
        let mut mark = edit.stroke.clone()?;
        match &mut mark.shape {
            Shape::Free(points) if points.len() < 2 => return None,
            Shape::Arrow(from, to) => *to = draw::arrow(*from, *to, mark.width, edit.natural)?,
            _ => {}
        }
        Some(mark)
    }

    pub(super) fn lift_mark(&mut self, cx: &mut Context<Self>) {
        let mark = self.kept_stroke();
        if let Some(edit) = &mut self.edit
            && edit.stroke.take().is_some()
        {
            if let Some(mark) = mark {
                self.add(mark);
            }
            cx.notify();
        }
    }

    pub(super) fn draw_key(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &self.edit else {
            return;
        };
        // The field takes its own keys.
        if edit.label.is_some() {
            return;
        }
        let keys = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if keys.secondary(cx) && !keys.shift && !keys.alt && key == "z" {
            self.undo(cx);
            return cx.stop_propagation();
        }
        if keys.control || keys.platform || keys.alt || keys.shift {
            return;
        }
        if let Some(&(tool, ..)) = TOOLS.iter().find(|(_, shortcut, ..)| *shortcut == key) {
            self.select_tool(tool, window, cx);
        } else {
            match key {
                // Enter on a focused button presses that button instead.
                "enter" if self.focus.is_focused(window) => {
                    // At the discard question, only its buttons answer.
                    if self.edit.as_ref().is_some_and(|edit| !edit.asking) {
                        self.done(window, cx)
                    }
                }
                "left" | "right" if !self.unsaved(cx) => {
                    self.navigate(if key == "left" { -1 } else { 1 }, window, cx)
                }
                "left" | "right" => {}
                _ => return,
            }
        }
        cx.stop_propagation();
    }

    /// Puts the drawing into a new file, which takes the picture's place in the
    /// draft.
    fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_label(window, cx);
        let Some(edit) = &mut self.edit else {
            return;
        };
        if edit.saving || edit.stroke.is_some() {
            return;
        }
        if edit.marks.is_empty() {
            return self.discard_drawing(window, cx);
        }
        let (Some(Ok(loaded)), Some(scope), Some(old)) =
            (&self.loaded, &self.scope, &self.items[self.index].draft)
        else {
            return;
        };
        edit.saving = true;
        edit.asking = false;
        edit.failed = false;
        let (bytes, marks) = (loaded.bytes.clone(), edit.marks.clone());
        let (thread, workdir, old) = (scope.thread.clone(), scope.workdir.clone(), old.clone());
        let name = self.items[self.index].name.to_string();
        let written = cx.background_spawn(async move {
            let (bytes, ending) = draw::flatten(&bytes, &marks).ok()?;
            let mut name = PathBuf::from(name);
            if ending == "png" {
                name.set_extension(ending);
            }
            let path = crate::snapshot::store_private(name.to_str()?, &bytes).ok()?;
            Some(crate::workspace::composer_limits::fitted(path, false))
        });
        cx.spawn_in(window, async move |this, cx| {
            let written = written.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let label = written.as_ref().and_then(|path| {
                    let workspace = this.workspace.as_ref()?;
                    workspace
                        .update(cx, |ws, cx| {
                            ws.replace_draft_picture(&thread, &workdir, &old, path, cx)
                        })
                        .ok()?
                });
                let (Some(path), Some(label)) = (written, label) else {
                    if let Some(edit) = &mut this.edit {
                        edit.saving = false;
                        edit.failed = true;
                    }
                    return cx.notify();
                };
                let item = &mut this.items[this.index];
                item.name = crate::workspace::composer_attachments::file_name(&label).into();
                item.draft = Some(label);
                item.path = Some((path.clone(), workdir));
                // "Copy snapshot" must not hand back what the drawing covered.
                if let Some(snap) = &mut item.snap {
                    snap.picture = Some(PictureAt::Draft(path.clone()));
                }
                item.content = Content::Picture(Arc::new(move || picture_bytes(&path)));
                this.load(window, cx);
                window.focus(&this.focus, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The canvas over the picture: what is drawn, and what is being drawn.
    pub(super) fn drawing_layer(&self, window: &Window, cx: &App) -> Option<Vec<Mark>> {
        let edit = self.edit.as_ref()?;
        let mut marks = edit.marks.clone();
        marks.extend(self.kept_stroke());
        marks.extend(self.typed_label(window, cx));
        Some(marks)
    }

    pub(super) fn paint_drawing(
        marks: &[Mark],
        bounds: gpui_kit::Bounds<Pixels>,
        natural: f32,
        window: &mut Window,
        cx: &mut App,
    ) {
        if natural > 0. {
            let scale = f32::from(bounds.size.width) / natural;
            paint_marks(marks, bounds.origin, scale, window, cx);
        }
    }

    /// The field of a new label, over the picture of `view`'s size.
    pub(super) fn label_field(&self, view: (f32, f32)) -> Option<AnyElement> {
        let edit = self.edit.as_ref()?;
        let label = edit.label.as_ref()?;
        let at = (
            label.anchor.0 / edit.natural.0 * view.0,
            label.anchor.1 / edit.natural.1 * view.1,
        );
        let top = if at.1 > view.1 / 2. {
            (at.1 - 36.).max(0.)
        } else {
            at.1 + 28.
        };
        Some(
            div()
                .id("media-text-label")
                .test_support()
                .occlude()
                .absolute()
                .left(px(at.0.min(view.0 - FIELD).max(0.)))
                .top(px(top))
                .w(px(FIELD))
                .rounded_md()
                .bg(gpui_kit::black())
                .text_color(gpui_kit::white())
                .child(Input::new(&label.input).small())
                .into_any_element(),
        )
    }

    /// Takes the header's place while drawing, so the picture does not move.
    pub(super) fn toolbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(edit) = &self.edit else {
            return gpui_kit::Empty.into_any_element();
        };
        let row = |bar: gpui_kit::Div| {
            h_flex()
                .h(px(HEADER))
                .w_full()
                .justify_center()
                .child(bar)
                .into_any_element()
        };
        let bar = h_flex()
            .h_full()
            .px_2()
            .gap_1()
            .rounded_lg()
            .bg(gpui_kit::black().opacity(0.9))
            .text_color(gpui_kit::white());
        if edit.asking {
            let bar = bar
                .gap_2()
                .child(
                    div()
                        .id("media-draw-question")
                        .test_support()
                        .text_sm()
                        .role(Role::Status)
                        .aria_label("Discard your drawing?")
                        .child("Discard your drawing?"),
                )
                .child(
                    Button::new("media-draw-keep")
                        .label("Keep drawing")
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.step_back(window, cx))),
                )
                .child(
                    Button::new("media-draw-discard")
                        .label("Discard")
                        .small()
                        .danger()
                        .on_click(
                            cx.listener(|this, _, window, cx| this.discard_drawing(window, cx)),
                        ),
                );
            return row(bar);
        }
        let (tool, color, saving) = (edit.tool, edit.color, edit.saving);
        let undo = edit.history.is_empty() && edit.label.is_none();
        let chosen = |on: bool| {
            div().flex().rounded_md().border_1().border_color(if on {
                gpui_kit::white()
            } else {
                gpui_kit::transparent_black()
            })
        };
        let tools = TOOLS.map(|(to, _, id, label)| {
            let icon = match to {
                Tool::Draw => IconName::Pencil,
                Tool::Arrow => IconName::MoveUpRight,
                Tool::Text => IconName::Type,
                Tool::Erase => IconName::Eraser,
            };
            chosen(to == tool).child(
                media_button(id, icon, label, cx)
                    .small()
                    .selected(to == tool)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select_tool(to, window, cx)),
                    ),
            )
        });
        let names = std::iter::once("Theme color").chain(draw::COLORS.map(|(name, _)| name));
        let colors: Vec<_> = names
            .enumerate()
            .map(|(ix, name)| {
                let swatch: gpui_kit::Hsla = gpui_kit::rgb(self.ink(ix, cx).0).into();
                // The dot is a child: the kit dims a button's own fill.
                let dot = div()
                    .size(px(16.))
                    .rounded_full()
                    .border_1()
                    .border_color(gpui_kit::white().opacity(0.3))
                    .bg(swatch);
                let clear = gpui_kit::transparent_black();
                chosen(ix == color).child(
                    Button::new(("media-draw-color", ix))
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .color(clear)
                                .hover(gpui_kit::white().opacity(0.15))
                                .active(clear),
                        )
                        .small()
                        .child(dot)
                        .accessibility_label(name)
                        .tooltip(name)
                        .selected(ix == color)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(edit) = &mut this.edit {
                                edit.color = ix;
                                if edit.tool == Tool::Erase {
                                    edit.tool = Tool::Draw;
                                }
                                cx.notify();
                            }
                        })),
                )
            })
            .collect();
        let bar = bar
            .children(tools)
            .children(colors)
            .child(
                media_button("media-draw-undo", IconName::Undo2, "Undo", cx)
                    .small()
                    .disabled(undo || saving)
                    .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
            )
            .child(
                Button::new("media-draw-done")
                    .label("Done")
                    .small()
                    .primary()
                    .loading(saving)
                    .on_click(cx.listener(|this, _, window, cx| this.done(window, cx))),
            )
            .child(
                media_button("media-draw-cancel", IconName::X, "Cancel drawing", cx)
                    .small()
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_drawing(window, cx))),
            );
        row(bar)
    }

    /// Why Done did nothing.
    pub(super) fn drawing_failure(&self) -> Option<AnyElement> {
        self.edit.as_ref().filter(|edit| edit.failed)?;
        let text = "The drawing could not be saved. Try again or cancel.";
        Some(
            div()
                .id("media-draw-failed")
                .test_support()
                .px_2()
                .rounded_md()
                .bg(gpui_kit::black())
                .text_xs()
                .text_color(gpui_kit::white())
                .role(Role::Alert)
                .aria_label(text)
                .child(text)
                .into_any_element(),
        )
    }
}

impl Workspace {
    /// Puts `new` where `old` is in the draft of `thread`, on screen or not,
    /// and gives the name it has there. The file of `old` stays.
    pub(super) fn replace_draft_picture(
        &mut self,
        thread: &ThreadId,
        workdir: &Path,
        old: &str,
        new: &Path,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let on_screen = self.open.as_ref().is_some_and(|o| &o.thread.id == thread);
        let (files, origins) = if on_screen {
            (&mut self.attached_files, &mut self.attachment_origins)
        } else {
            let draft = self.drafts.get_mut(thread)?;
            (&mut draft.files, &mut draft.attachment_origins)
        };
        let at = files.iter().position(|file| file == old)?;
        let mut origin = crate::attachment_preview::PickedAttachment::pasted(new, workdir)?;
        origin.snap = origins.remove(old).and_then(|origin| origin.snap);
        let label = crate::workspace::util::attachment_label(new, workdir);
        files[at] = label.clone();
        origins.insert(label.clone(), origin);
        if on_screen {
            self.schedule_composer_draft_save(cx);
        } else if let Some(draft) = self.drafts.get(thread) {
            self.persist_composer_draft(thread, draft);
        }
        cx.notify();
        Some(label)
    }
}

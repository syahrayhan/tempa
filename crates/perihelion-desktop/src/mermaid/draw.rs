use gpui_kit::{
    AnyElement, Bounds, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    PathBuilder, Pixels, Point, StatefulInteractiveElement as _, Styled as _, Window,
    base::TestSupportExt as _, canvas, div, point, prelude::FluentBuilder as _, px, relative,
};

use super::{Link, Scene, SceneKind, Shape, XY, sequence};
use crate::theme::Palette;
use std::sync::Arc;

pub(crate) fn render(scene: &Arc<Scene>, palette: Palette) -> AnyElement {
    render_scene(scene, palette, "preview", false)
}

pub(crate) fn render_inline(scene: &Arc<Scene>, palette: Palette) -> AnyElement {
    render_scene(scene, palette, "inline", true)
}

fn compact_overview(scene: &Scene) -> bool {
    // Do not paint full-sized words into tiny shapes on long charts. Keep a
    // readable sample of the labels below the overview, outside the drawing.
    (720_f32 / scene.width).min(350. / scene.height) < 0.70
}

fn render_scene(scene: &Arc<Scene>, palette: Palette, id: &str, inline: bool) -> AnyElement {
    let snapshot = scene.clone();
    let sequence = scene.kind == SceneKind::Sequence;
    let summary = if sequence {
        format!(
            "Static sequence · {} participants · {} messages",
            scene.nodes.len(),
            scene.edges.len()
        )
    } else {
        format!(
            "Static flowchart · {} nodes · {} links",
            scene.nodes.len(),
            scene.edges.len()
        )
    };
    let drawing = drawing(scene, palette, id, if inline { None } else { Some(1.) });
    // Fit inside the chat without a nested scroller. Preserve the diagram's
    // geometry on narrow split panes and cap its effect on transcript height.
    let inline_width = scene.width.min(720.).min(scene.width * 350. / scene.height);
    let tap = scene.clone();
    let surface = div()
        .id(format!("{id}-mermaid-open-surface"))
        .cursor_pointer()
        .on_click(move |_, w, cx| super::viewer::open(tap.clone(), w, cx))
        .bg(palette.inset)
        .rounded(px(8.))
        .when(inline, |this| {
            this.w_full().min_w_0().max_w(px(inline_width))
        })
        .child(drawing);
    div()
        .when(inline, |this| this.w_full().min_w_0())
        .p_4()
        .flex()
        .flex_col()
        .items_start()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(summary),
                )
                .child(
                    crate::motion::Button::new(format!("{id}-mermaid-expand"))
                        .outline()
                        .label("Expand diagram")
                        .accessibility_label("Expand Mermaid diagram")
                        .on_click(move |_, window, cx| {
                            super::viewer::open(snapshot.clone(), window, cx);
                        }),
                ),
        )
        .child(surface)
        .when(inline && compact_overview(scene), |this| {
            let names = scene
                .nodes
                .iter()
                .map(|n| n.node.title.as_str())
                .collect::<Vec<_>>();
            let sample = match names.as_slice() {
                [a, b, .., last] if names.len() > 3 => format!("{a} · {b} · … · {last}"),
                _ => names.join(" · "),
            };
            this.child(
                div()
                    .id("inline-mermaid-overview-labels")
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .child(div().truncate().child(format!(
                        "{}: {sample}",
                        if sequence { "Participants" } else { "Nodes" }
                    ))),
            )
        })
        .into_any_element()
}

pub(super) fn drawing(
    scene: &Arc<Scene>,
    palette: Palette,
    id: &str,
    scale: Option<f32>,
) -> AnyElement {
    let painter = scene.clone();
    let overview = scale.is_none() && compact_overview(scene);
    div()
        .id(format!("{id}-mermaid-diagram"))
        .test_support()
        .relative()
        .when(scale.is_none(), |this| {
            this.w_full()
                .min_w_0()
                .aspect_ratio(scene.width / scene.height)
        })
        .when_some(scale, |this, z| {
            this.w(px(scene.width * z)).h(px(scene.height * z))
        })
        .flex_none()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| paint(&painter, palette, bounds, window),
            )
            .size_full(),
        )
        .children(scene.nodes.iter().enumerate().map(|(idx, node)| {
            let decision = node.node.shape == Shape::Decision;
            let actor = node.node.shape == Shape::Actor;
            let mut outline = div()
                .id(format!("{id}-mermaid-node-{idx}"))
                .test_support()
                .absolute()
                .left(relative((node.center.x - node.width / 2.) / scene.width))
                .top(relative((node.center.y - node.height / 2.) / scene.height))
                .w(relative(node.width / scene.width))
                .h(relative(node.height / scene.height))
                .flex()
                .items_center()
                .justify_center();
            if !decision && !actor {
                outline = outline
                    .border_1()
                    .border_color(palette.accent.opacity(0.85))
                    .bg(palette.surface)
                    .rounded(px(match node.node.shape {
                        Shape::Circle | Shape::Stadium => node.height / 2.,
                        Shape::Rounded => 13.,
                        Shape::Box | Shape::Decision | Shape::Actor => 3.,
                    } * scale.unwrap_or(1.)));
            }
            outline
                .when(actor, |outline| outline.flex_col().justify_end())
                .overflow_hidden()
                .when(!overview, |outline| {
                    outline.child(
                        div()
                            .w(relative(match node.node.shape {
                                Shape::Decision => 0.60,
                                Shape::Circle => 0.66,
                                _ => 0.84,
                            }))
                            .text_center()
                            .text_xs()
                            .when_some(scale, |this, z| {
                                this.text_size(px(12. * z)).line_height(px(15. * z))
                            })
                            .line_clamp(2)
                            .when(actor, |label| label.h(relative(0.45)))
                            .child(node.node.title.clone()),
                    )
                })
        }))
        .children(scene.edges.iter().enumerate().filter_map(|(idx, edge)| {
            if overview {
                return None;
            }
            let label = edge.edge.title.as_ref()?;
            let sequence = scene.kind == SceneKind::Sequence;
            let width = if sequence {
                sequence::caption_width(label)
            } else {
                (label.chars().count() as f32 * 7. + 14.).min(184.)
            };
            let height = if sequence { 32. } else { 22. };
            Some(
                div()
                    .id(format!("{id}-mermaid-edge-{idx}"))
                    .test_support()
                    .absolute()
                    .left(relative(
                        (edge.label_at.x - width / 2.).clamp(3., scene.width - width - 3.)
                            / scene.width,
                    ))
                    .top(relative(
                        (edge.label_at.y - (height / 2. + 1.)).max(0.) / scene.height,
                    ))
                    .w(relative(width / scene.width))
                    .h(relative(height / scene.height))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(palette.inset)
                    .rounded(px(6.))
                    .text_xs()
                    .when_some(scale, |this, z| {
                        this.text_size(px(12. * z)).line_height(px(15. * z))
                    })
                    .text_color(palette.text_secondary)
                    .child(
                        div()
                            .max_w_full()
                            .when(sequence, |label| label.text_center().line_clamp(2))
                            .when(!sequence, |label| label.truncate())
                            .child(label.clone()),
                    ),
            )
        }))
        .children(
            scene
                .notes
                .iter()
                .enumerate()
                .filter(|_| !overview)
                .map(|(idx, note)| {
                    div()
                        .id(format!("{id}-mermaid-note-{idx}"))
                        .test_support()
                        .absolute()
                        .left(relative((note.center.x - note.width / 2.) / scene.width))
                        .top(relative((note.center.y - 19.) / scene.height))
                        .w(relative(note.width / scene.width))
                        .h(relative(38. / scene.height))
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(palette.accent.opacity(0.55))
                        .bg(palette.surface)
                        .text_xs()
                        .when_some(scale, |this, z| {
                            this.text_size(px(12. * z)).line_height(px(15. * z))
                        })
                        .child(
                            div()
                                .w(relative(0.92))
                                .text_center()
                                .line_clamp(2)
                                .child(note.text.clone()),
                        )
                }),
        )
        .into_any_element()
}
fn paint(scene: &Scene, palette: Palette, bounds: Bounds<Pixels>, window: &mut Window) {
    let sx = f32::from(bounds.size.width) / scene.width;
    let sy = f32::from(bounds.size.height) / scene.height;
    let at = |p: XY| {
        point(
            bounds.origin.x + px(p.x * sx),
            bounds.origin.y + px(p.y * sy),
        )
    };
    for lifeline in &scene.lifelines {
        paint_line(
            lifeline,
            &at,
            px(1.),
            true,
            palette.text_secondary.opacity(0.55),
            window,
        );
    }
    for step in &scene.edges {
        paint_line(
            &step.path,
            &at,
            px(1.5),
            matches!(step.edge.link, Link::Dashed | Link::DottedLine),
            palette.text_secondary,
            window,
        );
        if matches!(step.edge.link, Link::Arrow | Link::Dashed)
            && let Some(arrow) = arrowhead(&step.path)
        {
            paint_polygon(&arrow.map(at), palette.text_secondary, window);
        }
    }
    for placed in scene
        .nodes
        .iter()
        .filter(|node| node.node.shape == Shape::Actor)
    {
        let x = placed.center.x;
        let y = placed.center.y - 25.;
        let color = palette.accent;
        let mut head = PathBuilder::stroke(px(1.25));
        let circle: Vec<_> = (0..12)
            .map(|i| {
                let angle = i as f32 * std::f32::consts::TAU / 12.;
                at(XY::new(x + angle.cos() * 5., y + angle.sin() * 5.))
            })
            .collect();
        head.add_polygon(&circle, true);
        if let Ok(path) = head.build() {
            window.paint_path(path, color);
        }
        for segment in [
            [XY::new(x, y + 5.), XY::new(x, y + 17.)],
            [XY::new(x - 10., y + 10.), XY::new(x + 10., y + 10.)],
            [XY::new(x - 8., y + 26.), XY::new(x, y + 17.)],
            [XY::new(x, y + 17.), XY::new(x + 8., y + 26.)],
        ] {
            paint_line(&segment, &at, px(1.25), false, color, window);
        }
    }
    // Decision nodes have a real rhombus, not a rotated text label.
    for placed in scene
        .nodes
        .iter()
        .filter(|node| node.node.shape == Shape::Decision)
    {
        let (x, y) = (placed.center.x, placed.center.y);
        let vertices = [
            at(XY::new(x - placed.width / 2., y)),
            at(XY::new(x, y - placed.height / 2.)),
            at(XY::new(x + placed.width / 2., y)),
            at(XY::new(x, y + placed.height / 2.)),
        ];
        paint_polygon(&vertices, palette.accent_surface, window);
        let mut border = PathBuilder::stroke(px(1.3));
        border.add_polygon(&vertices, true);
        if let Ok(border) = border.build() {
            window.paint_path(border, palette.accent);
        }
    }
}

fn paint_line(
    path: &[XY],
    at: &impl Fn(XY) -> Point<Pixels>,
    width: Pixels,
    dotted: bool,
    color: Hsla,
    window: &mut Window,
) {
    let mut line = PathBuilder::stroke(width);
    if dotted {
        for pair in path.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let distance = dx.hypot(dy);
            if distance <= 0. {
                continue;
            }
            let along = |offset: f32| {
                let t = offset / distance;
                at(XY::new(a.x + dx * t, a.y + dy * t))
            };
            let mut offset = 0.;
            while offset < distance {
                line.move_to(along(offset));
                line.line_to(along((offset + 4.).min(distance)));
                offset += 8.;
            }
        }
    } else {
        let vertices: Vec<_> = path.iter().copied().map(at).collect();
        line.add_polygon(&vertices, false);
    }
    if let Ok(line) = line.build() {
        window.paint_path(line, color);
    }
}

fn paint_polygon(points: &[Point<Pixels>], color: Hsla, window: &mut Window) {
    let mut polygon = PathBuilder::fill();
    polygon.add_polygon(points, true);
    if let Ok(path) = polygon.build() {
        window.paint_path(path, color);
    }
}

fn arrowhead(path: &[XY]) -> Option<[XY; 3]> {
    let end = *path.last()?;
    let prev = path.iter().rev().copied().find(|p| *p != end)?;
    let (dx, dy) = (end.x - prev.x, end.y - prev.y);
    let length = dx.hypot(dy);
    let (ux, uy) = (dx / length, dy / length);
    let base = XY::new(end.x - ux * 8., end.y - uy * 8.);
    Some([
        end,
        XY::new(base.x + uy * 3.5, base.y - ux * 3.5),
        XY::new(base.x - uy * 3.5, base.y + ux * 3.5),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_an_oriented_arrow_even_with_repeated_points() {
        let start = XY::new(0., 40.);
        let end = XY::new(0., 10.);
        assert_eq!(
            arrowhead(&[start, end, end]),
            Some([end, XY::new(-3.5, 18.), XY::new(3.5, 18.)])
        );
        assert!(arrowhead(&[end, end]).is_none());
    }
}

use gpui_kit::{
    AnyElement, Bounds, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    PathBuilder, Pixels, Point, Styled as _, Window, base::TestSupportExt as _, canvas, div, point,
    px,
};

use super::{Link, Scene, Shape, XY};
use crate::theme::Palette;
use std::sync::Arc;

pub(in crate::preview_view) fn render(scene: &Arc<Scene>, palette: Palette) -> AnyElement {
    let painter = scene.clone();
    let drawing = div()
        .id("preview-mermaid-diagram")
        .test_support()
        .relative()
        .w(px(scene.width))
        .h(px(scene.height))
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
            let mut outline = div()
                .id(format!("preview-mermaid-node-{idx}"))
                .test_support()
                .absolute()
                .left(px(node.center.x - node.width / 2.))
                .top(px(node.center.y - node.height / 2.))
                .w(px(node.width))
                .h(px(node.height))
                .flex()
                .items_center()
                .justify_center();
            if !decision {
                outline = outline
                    .border_1()
                    .border_color(palette.accent.opacity(0.85))
                    .bg(palette.surface)
                    .rounded(px(match node.node.shape {
                        Shape::Circle | Shape::Stadium => node.height / 2.,
                        Shape::Rounded => 13.,
                        Shape::Box | Shape::Decision => 3.,
                    }));
            }
            outline.child(
                div()
                    .w(px(node.width
                        * match node.node.shape {
                            Shape::Decision => 0.60,
                            Shape::Circle => 0.66,
                            _ => 0.84,
                        }))
                    .text_center()
                    .text_xs()
                    .line_clamp(2)
                    .child(node.node.title.clone()),
            )
        }))
        .children(scene.edges.iter().enumerate().filter_map(|(idx, edge)| {
            let label = edge.edge.title.as_ref()?;
            let width = (label.chars().count() as f32 * 7. + 14.).min(184.);
            Some(
                div()
                    .id(format!("preview-mermaid-edge-{idx}"))
                    .test_support()
                    .absolute()
                    .left(px(
                        (edge.label_at.x - width / 2.).clamp(3., scene.width - width - 3.)
                    ))
                    .top(px((edge.label_at.y - 12.).max(0.)))
                    .w(px(width))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(palette.inset)
                    .rounded(px(6.))
                    .text_xs()
                    .text_color(palette.text_secondary)
                    .child(div().truncate().child(label.clone())),
            )
        }));
    div()
        .p_4()
        .flex()
        .flex_col()
        .items_start()
        .gap_3()
        .child(
            div()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(format!(
                    "Static flowchart · {} nodes · {} links",
                    scene.nodes.len(),
                    scene.edges.len()
                )),
        )
        .child(div().bg(palette.inset).rounded(px(8.)).child(drawing))
        .into_any_element()
}

fn paint(scene: &Scene, palette: Palette, bounds: Bounds<Pixels>, window: &mut Window) {
    let at = |p: XY| point(bounds.origin.x + px(p.x), bounds.origin.y + px(p.y));
    for step in &scene.edges {
        let color = palette.text_secondary;
        let mut line = PathBuilder::stroke(px(1.5));
        if step.edge.link == Link::Dashed {
            for pair in step.path.windows(2) {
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
            let vertices: Vec<_> = step.path.iter().copied().map(at).collect();
            line.add_polygon(&vertices, false);
        }
        if let Ok(line) = line.build() {
            window.paint_path(line, color);
        }
        if step.edge.link != Link::Line {
            if let Some(arrow) = arrowhead(&step.path) {
                paint_polygon(&arrow.map(at), palette.text_secondary, window);
            }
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

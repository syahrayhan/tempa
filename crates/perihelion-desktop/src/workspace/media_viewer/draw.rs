//! What is drawn on a picture (T3 Code's `annotationStroke.ts` and the geometry
//! of `ImageAnnotationOverlay.tsx`, MIT), in the picture's own pixels, and the
//! picture with it burned in.

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};

use image::{DynamicImage, ImageFormat, codecs::jpeg::JpegEncoder};
use resvg::{tiny_skia, usvg};

use crate::attachment_preview::{PreviewResult, decode};

/// Red, amber, green, white and black; the theme's colour goes before them.
pub(super) const COLORS: [(&str, u32); 5] = [
    ("Red", 0xef4444),
    ("Orange", 0xf59e0b),
    ("Green", 0x22c55e),
    ("White", 0xffffff),
    ("Black", 0x000000),
];
/// A stroke is this wide on screen, and a label this tall.
pub(super) const STROKE: f32 = 4.;
pub(super) const LABEL: f32 = 20.;

const FAILED: &str = "The drawing could not be saved. Try again or cancel.";

pub(super) type Point = (f32, f32);

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Shape {
    Free(Vec<Point>),
    /// From its tail to its tip.
    Arrow(Point, Point),
    /// Its text stands on the baseline that begins at `at`.
    Text {
        at: Point,
        text: String,
        size: f32,
        /// Its width, and the room above and below the baseline.
        extent: (f32, f32, f32),
        /// A light line around it, for a dark or the theme's colour.
        light: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Mark {
    pub(super) shape: Shape,
    pub(super) color: u32,
    pub(super) width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Segment {
    Move(Point),
    Line(Point),
    Quad { control: Point, to: Point },
}

/// A freehand stroke, smoothed through the middles of its points.
pub(super) fn stroke_path(points: &[Point]) -> Vec<Segment> {
    let Some((&first, rest)) = points.split_first() else {
        return Vec::new();
    };
    let mut path = vec![Segment::Move(first)];
    for pair in rest.windows(2) {
        let (control, next) = (pair[0], pair[1]);
        let to = ((control.0 + next.0) / 2., (control.1 + next.1) / 2.);
        path.push(Segment::Quad { control, to });
    }
    if let Some(&last) = rest.last() {
        path.push(Segment::Line(last));
    }
    path
}

/// An arrow from `from` towards `to`, cut at the picture's edge. None when it
/// is shorter than it is wide.
pub(super) fn arrow(from: Point, to: Point, width: f32, image: Point) -> Option<Point> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let reach = |d: f32, start: f32, edge: f32| {
        if d == 0. {
            1.
        } else {
            (if d > 0. { edge } else { 0. } - start) / d
        }
    };
    let fraction = 1f32
        .min(reach(dx, from.0, image.0))
        .min(reach(dy, from.1, image.1));
    (dx.hypot(dy) * fraction >= width).then_some((from.0 + dx * fraction, from.1 + dy * fraction))
}

/// The shaft and the two sides of the head of an arrow.
pub(super) fn arrow_path(from: Point, tip: Point, width: f32) -> Vec<Segment> {
    let (dx, dy) = (tip.0 - from.0, tip.1 - from.1);
    let angle = dy.atan2(dx);
    let head = (width * 4.5).min(dx.hypot(dy) * 0.65);
    let side = |angle: f32| (tip.0 - head * angle.cos(), tip.1 - head * angle.sin());
    let spread = std::f32::consts::PI / 7.;
    vec![
        Segment::Move(from),
        Segment::Line(tip),
        Segment::Move(side(angle - spread)),
        Segment::Line(tip),
        Segment::Line(side(angle + spread)),
    ]
}

/// A label asked for at `anchor`, its top there, made to stay on the picture.
/// `extent` is its width and the room above and below its baseline at `size`.
pub(super) fn place_label(
    anchor: Point,
    text: &str,
    size: f32,
    extent: (f32, f32, f32),
    image: Point,
    light: bool,
) -> Shape {
    let (width, above, below) = extent;
    let padding = size / 7. + 2.;
    let scale = 1f32
        .min(image.0 / (width + padding))
        .min(image.1 / (above + below + padding));
    let (size, width, above, below) = (size * scale, width * scale, above * scale, below * scale);
    let pad = size / 14.;
    let (left, right) = (pad, width + pad);
    let (top, bottom) = (above + pad, below + pad);
    let at = (
        anchor.0.min(image.0 - right).max(left),
        (anchor.1 + top).min(image.1 - bottom).max(top),
    );
    Shape::Text {
        at,
        text: text.to_owned(),
        size,
        extent: (width, above, below),
        light,
    }
}

fn near(point: Point, from: Point, to: Point, reach: f32) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = dx * dx + dy * dy;
    let along = if length == 0. {
        0.
    } else {
        (((point.0 - from.0) * dx + (point.1 - from.1) * dy) / length).clamp(0., 1.)
    };
    (point.0 - from.0 - along * dx).hypot(point.1 - from.1 - along * dy) <= reach
}

/// The mark the eraser takes at `point`: an arrow under it, else the last
/// stroke or label whose box holds it.
pub(super) fn hit(marks: &[Mark], point: Point) -> Option<usize> {
    let on_arrow = marks.iter().rposition(|mark| match &mark.shape {
        Shape::Arrow(from, tip) => {
            let path = arrow_path(*from, *tip, mark.width);
            let mut last = *from;
            path.into_iter().any(|segment| match segment {
                Segment::Move(to) => {
                    last = to;
                    false
                }
                Segment::Line(to) | Segment::Quad { to, .. } => {
                    let hit = near(point, last, to, mark.width);
                    last = to;
                    hit
                }
            })
        }
        _ => false,
    });
    on_arrow.or_else(|| {
        marks.iter().rposition(|mark| {
            let (min, max) = match &mark.shape {
                Shape::Free(points) => {
                    let pad = mark.width + 3.;
                    let mut min = (f32::MAX, f32::MAX);
                    let mut max = (f32::MIN, f32::MIN);
                    for &(x, y) in points {
                        min = (min.0.min(x - pad), min.1.min(y - pad));
                        max = (max.0.max(x + pad), max.1.max(y + pad));
                    }
                    (min, max)
                }
                Shape::Text {
                    at, extent, size, ..
                } => {
                    let pad = size / 14.;
                    (
                        (at.0 - pad, at.1 - extent.1 - pad),
                        (at.0 + extent.0 + pad, at.1 + extent.2 + pad),
                    )
                }
                Shape::Arrow(..) => return false,
            };
            point.0 >= min.0 && point.0 <= max.0 && point.1 >= min.1 && point.1 <= max.1
        })
    })
}

/// The line around a label, and how strong it is.
pub(super) fn outline(light: bool) -> (u32, f32) {
    if light {
        (0xffffff, 0.85)
    } else {
        (0x000000, 0.6)
    }
}

fn path_data(path: &[Segment]) -> String {
    let mut data = String::new();
    for segment in path {
        let _ = match segment {
            Segment::Move(p) => write!(data, "M {} {} ", p.0, p.1),
            Segment::Line(p) => write!(data, "L {} {} ", p.0, p.1),
            Segment::Quad { control: c, to: p } => {
                write!(data, "Q {} {} {} {} ", c.0, c.1, p.0, p.1)
            }
        };
    }
    data
}

fn escaped(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .fold(String::new(), |mut out, c| {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                c => out.push(c),
            }
            out
        })
}

/// The marks as a drawing the size of the picture.
fn drawing(marks: &[Mark], (width, height): (u32, u32)) -> String {
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" fill="none" stroke-linecap="round" stroke-linejoin="round">"#
    );
    for mark in marks {
        let color = mark.color;
        let line = |path: &[Segment]| {
            format!(
                r##"<path d="{}" stroke="#{color:06x}" stroke-width="{}"/>"##,
                path_data(path),
                mark.width
            )
        };
        match &mark.shape {
            Shape::Free(points) => svg.push_str(&line(&stroke_path(points))),
            Shape::Arrow(from, tip) => svg.push_str(&line(&arrow_path(*from, *tip, mark.width))),
            Shape::Text {
                at,
                text,
                size,
                light,
                ..
            } => {
                let (around, strength) = outline(*light);
                let _ = write!(
                    svg,
                    r##"<text x="{}" y="{}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-weight="600" font-size="{size}" fill="#{color:06x}" stroke="#{around:06x}" stroke-opacity="{strength}" stroke-width="{}" paint-order="stroke" xml:space="preserve">{}</text>"##,
                    at.0,
                    at.1,
                    size / 7.,
                    escaped(text)
                );
            }
        }
    }
    svg.push_str("</svg>");
    svg
}

/// Draws the marks over `pixels`.
fn burn(pixels: &mut image::RgbaImage, marks: &[Mark]) -> PreviewResult<()> {
    static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        Arc::new(fonts)
    });
    let options = usvg::Options {
        fontdb: FONTS.clone(),
        ..Default::default()
    };
    let svg = drawing(marks, pixels.dimensions());
    let tree = usvg::Tree::from_str(&svg, &options).map_err(|_| FAILED)?;
    let mut layer = tiny_skia::Pixmap::new(pixels.width(), pixels.height()).ok_or(FAILED)?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut layer.as_mut());
    for (under, over) in pixels.pixels_mut().zip(layer.pixels()) {
        let alpha = f32::from(over.alpha()) / 255.;
        if alpha == 0. {
            continue;
        }
        let kept = f32::from(under.0[3]) / 255. * (1. - alpha);
        let total = alpha + kept;
        // The layer's colours come multiplied by their alpha.
        for (channel, drawn) in under
            .0
            .iter_mut()
            .zip([over.red(), over.green(), over.blue()])
        {
            *channel = ((f32::from(drawn) + f32::from(*channel) * kept) / total).round() as u8;
        }
        under.0[3] = (total * 255.).round() as u8;
    }
    Ok(())
}

/// The picture in `bytes` with `marks` on it, at its own size, and the ending
/// of its file: a JPEG and a WebP stay one, anything else becomes a PNG.
pub(super) fn flatten(bytes: &[u8], marks: &[Mark]) -> PreviewResult<(Vec<u8>, &'static str)> {
    let format = image::guess_format(bytes).map_err(|_| FAILED)?;
    let mut pixels = decode(bytes.to_vec(), format)?.into_rgba8();
    burn(&mut pixels, marks)?;
    let mut out = std::io::Cursor::new(Vec::new());
    let ending = match format {
        ImageFormat::Jpeg => {
            DynamicImage::ImageRgba8(pixels)
                .into_rgb8()
                .write_with_encoder(JpegEncoder::new_with_quality(&mut out, 92))
                .map_err(|_| FAILED)?;
            "jpg"
        }
        ImageFormat::WebP => {
            pixels
                .write_to(&mut out, ImageFormat::WebP)
                .map_err(|_| FAILED)?;
            "webp"
        }
        _ => {
            pixels
                .write_to(&mut out, ImageFormat::Png)
                .map_err(|_| FAILED)?;
            "png"
        }
    };
    Ok((out.into_inner(), ending))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(color: u32) -> Mark {
        Mark {
            shape: Shape::Free(vec![(5., 20.), (20., 20.), (55., 20.)]),
            color,
            width: 6.,
        }
    }

    fn white(format: ImageFormat) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(60, 40, image::Rgb([255; 3]))
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn a_stroke_is_burned_in_at_the_pictures_own_size() {
        for (format, ending) in [
            (ImageFormat::Png, "png"),
            (ImageFormat::Jpeg, "jpg"),
            (ImageFormat::WebP, "webp"),
            (ImageFormat::Bmp, "png"),
        ] {
            let (bytes, got) = flatten(&white(format), &[stroke(0xef4444)]).unwrap();
            assert_eq!(got, ending);
            let picture = image::load_from_memory(&bytes).unwrap().into_rgb8();
            assert_eq!(picture.dimensions(), (60, 40));
            let [r, g, _] = picture.get_pixel(30, 20).0;
            assert!(r > 200 && g < 110, "{format:?} {r} {g}");
            assert!(picture.get_pixel(30, 2).0[1] > 240);
        }
    }

    #[test]
    fn a_label_is_burned_in_and_its_text_is_only_text() {
        let label = Mark {
            shape: place_label((4., 4.), "<a & b>", 16., (50., 15., 4.), (60., 40.), false),
            color: 0x000000,
            width: 4.,
        };
        let (bytes, _) = flatten(&white(ImageFormat::Png), &[label]).unwrap();
        let picture = image::load_from_memory(&bytes).unwrap().into_luma8();
        assert!(picture.pixels().any(|p| p.0[0] < 128), "no text drawn");
        assert!(flatten(b"no picture", &[stroke(0)]).is_err());
    }

    #[test]
    fn a_label_stays_on_the_picture() {
        let Shape::Text {
            at, size, extent, ..
        } = place_label(
            (590., 395.),
            "Label",
            20.,
            (60., 19., 5.),
            (600., 400.),
            true,
        )
        else {
            unreachable!()
        };
        assert!(at.0 + extent.0 <= 600. && at.1 + extent.2 <= 400.);
        assert_eq!(size, 20.);
        let Shape::Text { size, extent, .. } =
            place_label((0., 0.), "Wide", 20., (900., 19., 5.), (100., 100.), true)
        else {
            unreachable!()
        };
        assert!(size < 20. && extent.0 < 100.);
    }

    #[test]
    fn an_arrow_stops_at_the_edge_and_needs_a_length() {
        assert_eq!(
            arrow((10., 10.), (100., 10.), 4., (50., 50.)),
            Some((50., 10.))
        );
        assert_eq!(arrow((10., 10.), (11., 10.), 4., (50., 50.)), None);
    }

    #[test]
    fn the_eraser_takes_the_arrow_before_a_box() {
        let marks = [
            stroke(0),
            Mark {
                shape: Shape::Arrow((0., 0.), (50., 50.)),
                color: 0,
                width: 4.,
            },
        ];
        assert_eq!(hit(&marks, (25., 25.)), Some(1));
        assert_eq!(hit(&marks, (30., 20.)), Some(0));
        assert_eq!(hit(&marks, (55., 2.)), None);
    }

    #[test]
    fn a_stroke_is_smoothed_through_the_middles() {
        assert_eq!(
            stroke_path(&[(0., 0.), (2., 0.), (4., 2.)]),
            [
                Segment::Move((0., 0.)),
                Segment::Quad {
                    control: (2., 0.),
                    to: (3., 1.)
                },
                Segment::Line((4., 2.)),
            ]
        );
    }
}

//! Rasterize static vector artwork without loading resources or executing SVG.
use resvg::{tiny_skia, usvg};

const SVG_NODES: u32 = 4_000;
const MAX_DEPTH: usize = 48;
/// With a style sheet: finding what `* * *` means takes twice as long with
/// every level.
const MAX_STYLED_DEPTH: usize = 8;
const MAX_CSS: usize = 8_192;
/// The style sheet's length times the elements it is held against.
const MAX_STYLED: usize = 8_000_000;
const MAX_CLASS: usize = 128;
/// Of every attribute but the points of a shape: some take time that grows with
/// the square of their length.
const MAX_ATTRIBUTE: usize = 2_048;
const MAX_TEXT: usize = 256 * 1024;
const MAX_DASHES: f64 = 50_000.;
/// How often drawing may go over a picture of the largest size, by the count of
/// [`Work`]. What needs more is drawn smaller.
const MAX_WORK: f64 = 50.;
/// Groups inside each other that are drawn on a canvas of their own, each of
/// up to 25 times the picture.
const MAX_LAYERS: usize = 4;
const SVG_NS: &str = "http://www.w3.org/2000/svg";
const SUBSET: &str = "SVG preview supports static vector paths, shapes, fill and stroke. Text, filters, masks, reused groups and embedded resources are not supported.";

/// `text` drawn as a PNG at most `max_edge` wide and tall, and its size. `grow`
/// draws a smaller picture at that size too.
///
/// # Errors
/// When it is no SVG or uses more than plain shapes: nothing else keeps what
/// drawing it costs in bounds.
pub fn svg_to_png(text: &str, max_edge: u16, grow: bool) -> Result<(Vec<u8>, (u32, u32)), String> {
    // The drawing library panics on some numbers, which would end the app.
    let drawn = std::panic::catch_unwind(|| rasterize(text, f32::from(max_edge), grow));
    let raster = drawn.map_err(|_| "Couldn't draw this SVG.")??;
    let png = raster
        .encode_png()
        .map_err(|_| "Couldn't encode the SVG preview.")?;
    Ok((png, (raster.width(), raster.height())))
}

fn rasterize(text: &str, max_edge: f32, grow: bool) -> Result<tiny_skia::Pixmap, String> {
    if text.len() > MAX_TEXT {
        return Err("SVG exceeds the 256 KiB preview limit.".into());
    }
    let source = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            nodes_limit: SVG_NODES,
            ..Default::default()
        },
    )
    .map_err(|_| "Invalid SVG or XML exceeds the preview limits.")?;
    let root = source.root_element();
    if !root.has_tag_name((SVG_NS, "svg")) {
        return Err("The file does not contain an SVG root element.".into());
    }
    if source.descendants().any(|node| node.is_pi()) {
        return Err("External SVG instructions are not previewed.".into());
    }
    let sheets = || {
        root.descendants()
            .filter(|node| node.tag_name().name() == "style")
            .flat_map(|sheet| sheet.children())
            .filter_map(|text| text.text())
    };
    let css: usize = sheets().map(str::len).sum();
    let deepest = if css == 0 {
        MAX_DEPTH
    } else {
        MAX_STYLED_DEPTH
    };
    let elements = root.descendants().filter(roxmltree::Node::is_element);
    // `[d~=x]` reads a whole drawing for every element.
    if css > MAX_CSS || css * elements.count() > MAX_STYLED || sheets().any(|s| s.contains('[')) {
        return Err("SVG structure exceeds the preview limits.".into());
    }
    for node in root.descendants().filter(roxmltree::Node::is_element) {
        // No dynamic/recursive features, files or nested SVG images in the
        // first preview. Cap both document depth and paint surface.
        let tag = node.tag_name();
        if tag.namespace() != Some(SVG_NS)
            || !matches!(
                tag.name(),
                "svg"
                    | "g"
                    | "defs"
                    | "title"
                    | "desc"
                    | "path"
                    | "rect"
                    | "circle"
                    | "ellipse"
                    | "line"
                    | "polyline"
                    | "polygon"
                    | "linearGradient"
                    | "radialGradient"
                    | "stop"
                    | "style"
            )
        {
            return Err(SUBSET.into());
        }
        let too_long = |attr: roxmltree::Attribute| {
            let most = match attr.name() {
                "d" | "points" => MAX_TEXT,
                "class" if css > 0 => MAX_CLASS,
                _ => MAX_ATTRIBUTE,
            };
            attr.value().len() > most
        };
        if node.ancestors().take(deepest + 1).count() > deepest
            || node.attributes().len() > 64
            || node.attributes().any(too_long)
        {
            return Err("SVG structure exceeds the preview limits.".into());
        }
        // Never load data, local or remote references. Local CSS references to
        // simple gradients remain usable; usvg never fetches CSS itself.
        if node
            .attributes()
            .any(|attr| attr.name() == "href" || attr.name().starts_with("on"))
        {
            return Err("SVG links and event handlers are not previewed.".into());
        }
    }
    let options = usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_xmltree(&source, &options)
        .map_err(|_| "Couldn't parse a static SVG drawing.")?;
    let size = tree.size();
    let mut work = Work::new(size);
    if !work.add(tree.root(), 0) || work.dashes > MAX_DASHES {
        return Err(SUBSET.into());
    }
    let fits = f64::from(max_edge) / f64::from(size.width().max(size.height()));
    let mut scale = if grow { fits } else { fits.min(1.) };
    let most = MAX_WORK * f64::from(max_edge) * f64::from(max_edge);
    while work.at(scale) > most {
        scale *= 0.8;
    }
    let dimension = |edge| {
        (f64::from(edge) * scale)
            .round()
            .clamp(1., f64::from(max_edge)) as u32
    };
    let (w, h) = (dimension(size.width()), dimension(size.height()));
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("Couldn't allocate the preview image.")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale as f32, scale as f32),
        &mut pixmap.as_mut(),
    );
    Ok(pixmap)
}

/// About what drawing a tree costs, at the size the file gives itself.
struct Work {
    width: f64,
    height: f64,
    /// Pixels painted: more for a gradient, by its stops, and for a canvas that
    /// is laid over what is below it.
    area: f64,
    /// Rows, or columns, of pixels the outlines go through.
    rows: f64,
    dashes: f64,
}

impl Work {
    fn new(size: usvg::Size) -> Self {
        Self {
            width: size.width().into(),
            height: size.height().into(),
            area: 0.,
            rows: 0.,
            dashes: 0.,
        }
    }

    fn at(&self, scale: f64) -> f64 {
        self.area * scale * scale + self.rows * scale
    }

    /// The part of `area` within the picture and `beyond` times its size around it.
    fn within(&self, area: usvg::Rect, beyond: f64) -> f64 {
        let part = |from: f32, to: f32, edge: f64| {
            let clamp = |at: f32| f64::from(at).clamp(-beyond * edge, (1. + beyond) * edge);
            clamp(to) - clamp(from)
        };
        part(area.left(), area.right(), self.width) * part(area.top(), area.bottom(), self.height)
    }

    /// Counts what is below `group`. `false` when that asks for a filter, which
    /// an attribute or a style can do too, or for many canvases at once.
    fn add(&mut self, group: &usvg::Group, layers: usize) -> bool {
        let layers = layers + usize::from(group.should_isolate());
        if layers > MAX_LAYERS || !group.filters().is_empty() {
            return false;
        }
        if group.should_isolate() {
            self.area += 4. * self.within(group.abs_layer_bounding_box().to_rect(), 2.);
        }
        group.children().iter().all(|node| match node {
            usvg::Node::Group(group) => self.add(group, layers),
            usvg::Node::Path(path) => {
                self.add_path(path);
                true
            }
            _ => false,
        })
    }

    fn add_path(&mut self, path: &usvg::Path) {
        use tiny_skia::PathSegment;
        let area = self.within(path.abs_stroke_bounding_box(), 0.);
        let shades = |paint: &usvg::Paint| match paint {
            usvg::Paint::LinearGradient(gradient) => 2. + gradient.stops().len() as f64,
            usvg::Paint::RadialGradient(gradient) => 2. + gradient.stops().len() as f64,
            _ => 1.,
        };
        let (sx, sy) = path.abs_transform().get_scale();
        let scale = f64::from(sx.max(sy));
        // Thin lines are drawn by the column where they are flat.
        let edge = self.width.max(self.height);
        // `turns` are the joins of a stroke: a curve has some inside too.
        let (mut length, mut rows, mut turns) = (0., 0., 0.);
        let (mut at, mut start) = (tiny_skia::Point::zero(), tiny_skia::Point::zero());
        for segment in path.data().segments() {
            // No longer than the way along its control points.
            let points = match segment {
                PathSegment::MoveTo(to) => {
                    (at, start) = (to, to);
                    continue;
                }
                PathSegment::LineTo(to) => [to; 3],
                PathSegment::QuadTo(one, to) => [one, to, to],
                PathSegment::CubicTo(one, two, to) => [one, two, to],
                PathSegment::Close => [start; 3],
            };
            let mut part = 0.;
            for to in points {
                part += f64::from(at.distance(to));
                at = to;
            }
            length += part;
            rows += (part * scale).min(edge);
            turns += match segment {
                PathSegment::LineTo(_) | PathSegment::Close => 1.,
                _ => 4.,
            };
        }
        // A row costs about the same for one pixel as for some, and its paint is
        // set up each time.
        if let Some(fill) = path.fill() {
            self.area += area * shades(fill.paint());
            self.rows += 4. * rows * shades(fill.paint());
        }
        if let Some(stroke) = path.stroke() {
            self.area += area * shades(stroke.paint());
            let mut dashes = 0.;
            if let Some(lengths) = stroke.dasharray() {
                let period: f64 = lengths.iter().copied().map(f64::from).sum();
                dashes = length / period * lengths.len() as f64;
            }
            self.dashes += dashes;
            // Each join and dash has edges as long as the stroke is wide, many of
            // them over each other.
            let miter = f64::from(stroke.miterlimit().get() / 4.).max(1.);
            let wide = f64::from(stroke.width().get()) * scale;
            self.rows += shades(stroke.paint())
                * (24. * rows
                    + 64. * turns * (wide * miter).min(edge)
                    + 64. * dashes * wide.min(edge));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_static_paint_and_limits_the_number_of_pixels() {
        let text = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200000" height="100000">
            <rect width="200000" height="100000" fill="red" /></svg>"#;
        let pixmap = rasterize(text, 1_600., false).unwrap();
        assert_eq!((pixmap.width(), pixmap.height()), (1_600, 800));
        let pixel = pixmap.pixel(80, 80).unwrap();
        assert_eq!(
            (pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()),
            (255, 0, 0, 255)
        );
    }

    #[test]
    fn a_small_file_that_is_dear_to_draw_is_refused_at_once() {
        let nested = |levels: usize, group: &str, inside: &str| {
            format!("{}{inside}{}", group.repeat(levels), "</g>".repeat(levels))
        };
        let rect = "<rect width='1e6' height='1e6'/>";
        let blurs = format!("<g filter='{}'>{rect}</g>", "blur(5) ".repeat(2_000));
        let stars = format!("<style>{}q{{fill:red}}</style>", "* ".repeat(12));
        let svg = |body: &str| format!("<svg xmlns='{SVG_NS}' width='50' height='50'>{body}</svg>");
        let started = std::time::Instant::now();
        for body in [
            // A layer hundreds of times the picture.
            nested(
                1,
                "<g transform='matrix(1 1 1 1.1 0 0)' filter='blur(1)'>",
                rect,
            ),
            nested(1, "<g style='filter:blur(1)'>", rect),
            format!("<style>g{{filter:blur(1)}}</style><g>{rect}</g>"),
            blurs,
            nested(MAX_LAYERS + 1, "<g opacity='.9'>", rect),
            format!("{stars}{}", nested(44, "<g>", rect)),
            format!("<style>{}</style>", "a{b:c}".repeat(2_000)),
            // A long value read again and again.
            format!(
                "<style>{}q{{}}</style><g class='{}'>{}</g>",
                ".b>*,".repeat(1_600),
                " ".repeat(200_000),
                rect.repeat(20)
            ),
            format!("<style>{}q{{}}</style>{rect}", "[d~=x]>*,".repeat(800)),
            format!("<g style='{}'>{rect}</g>", "fill:red;".repeat(20_000)),
            "<path stroke='red' stroke-dasharray='.1 .1' d='M0 0H99000'/>".repeat(10),
            format!(
                "<style>{}q{{}}</style>{}",
                "b,".repeat(4_000),
                "<g/>".repeat(2_000)
            ),
            format!("<title>{}</title>", " ".repeat(MAX_TEXT)),
        ] {
            assert!(svg_to_png(&svg(&body), 64, true).is_err(), "{body:.80}");
        }
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());

        // Dear by what it covers: drawn smaller.
        let stops = "<stop stop-color='red'/>".repeat(3_800);
        for (body, edge) in [
            (
                format!("<g opacity='.9' style='mix-blend-mode:luminosity'>{rect}</g>")
                    .repeat(1_300),
                256,
            ),
            (nested(MAX_LAYERS, "<g opacity='.9'>", rect), 1_600),
            (
                format!(
                    "<linearGradient id='a'>{stops}</linearGradient>{}",
                    "<path fill='url(#a)' d='M0 0h50v50H0'/>".repeat(20)
                ),
                256,
            ),
            (
                format!("<path d='M0 0{}'/>", "L1 50L2 0".repeat(25_000)),
                1_600,
            ),
            (
                "<path stroke='red' stroke-width='99' stroke-dasharray='.001 .001' d='M0 25H49'/>"
                    .to_owned(),
                1_600,
            ),
            (
                format!(
                    "<path stroke='red' stroke-width='2' stroke-linejoin='round' d='M9 9{}'/>",
                    "h1h-1".repeat(50_000)
                ),
                1_600,
            ),
            (
                format!(
                    "<radialGradient id='a'><stop stop-color='red'/><stop offset='.5'/>\
                     <stop offset='1'/></radialGradient>\
                     <path fill='none' stroke='url(#a)' stroke-width='.002' d='M0 0{}'/>",
                    "L1 50L2 0".repeat(4_000)
                ),
                1_600,
            ),
            (
                format!(
                    "<path stroke='red' stroke-width='9' d='M9 9{}'/>",
                    "c1 1 0 1 1 0".repeat(14_000)
                ),
                1_600,
            ),
        ] {
            let started = std::time::Instant::now();
            let (_, (width, _)) = svg_to_png(&svg(&body), edge, true).unwrap();
            let took = started.elapsed();
            assert!(width < u32::from(edge), "{width}: {body:.80}");
            assert!(took.as_secs() < 20, "{took:?}: {body:.80}");
        }

        // A wide, low picture: lines along it.
        let stops = "<stop stop-color='red'/>".repeat(10);
        let flat = format!(
            "<svg xmlns='{SVG_NS}' width='1600' height='8'>\
             <radialGradient id='a'>{stops}</radialGradient>\
             <path fill='none' stroke='url(#a)' stroke-width='.002' d='M0 0{}'/></svg>",
            "L1600 8L0 0".repeat(20_000)
        );
        let started = std::time::Instant::now();
        svg_to_png(&flat, 1_600, false).unwrap();
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());

        // Numbers the drawing library panics on.
        let odd = format!(
            "<svg xmlns='{SVG_NS}' width='1e10' height='16' \
             viewBox='0 16777217 1e-20 1e10'><circle r='1e38'/></svg>"
        );
        assert!(svg_to_png(&odd, 256, true).is_err());

        // What drawing programs write stays.
        let usual = format!(
            "<svg xmlns='{SVG_NS}' viewBox='0 0 24 24'><style>/* Layer 1 */ .a, .b {{ fill: none; \
             stroke: #000 }}</style><g><g opacity='.5'><path class='a' d='M0 0h9v9z'/></g></g></svg>"
        );
        assert_eq!(svg_to_png(&usual, 64, true).unwrap().1, (64, 64));
    }

    #[test]
    fn rejects_embedded_or_externally_linked_content_and_recursive_graphs() {
        let refused = |text: String| rasterize(&text, 64., true).is_err();
        for body in [
            r#"<image href="file:///not-a-fixture" />"#,
            r#"<image href="data:image/png;base64,xyz" />"#,
            r#"<foreignObject><p>Not SVG</p></foreignObject>"#,
            r#"<script>alert(1)</script>"#,
            r##"<use href="#a" />"##,
            r#"<rect onclick="alert(1)" />"#,
        ] {
            let text = format!("<svg xmlns='{SVG_NS}' width='50' height='50'>{body}</svg>");
            assert!(refused(text), "{body}");
        }
        assert!(refused(format!(
            "<!DOCTYPE svg SYSTEM 'file:///nope'><svg xmlns='{SVG_NS}'/>"
        )));
        assert!(refused(format!(
            "<?xml-stylesheet href='https://example.invalid' ?><svg xmlns='{SVG_NS}'/>"
        )));
    }
}

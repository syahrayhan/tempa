//! Rasterize static vector artwork without loading resources or executing SVG.
use resvg::{tiny_skia, usvg};

const SVG_NODES: u32 = 4_000;
const MAX_DEPTH: usize = 48;
const SVG_NS: &str = "http://www.w3.org/2000/svg";
const SUBSET: &str = "SVG preview supports static vector paths, shapes, fill and stroke. Text, filters, masks, reused groups and embedded resources are not supported.";

/// `text` drawn as a PNG at most `max_edge` wide and tall, and its size. `grow`
/// draws a smaller picture at that size too.
///
/// # Errors
/// When it is no SVG or uses more than plain shapes: nothing else keeps what
/// drawing it costs in bounds.
pub fn svg_to_png(text: &str, max_edge: u16, grow: bool) -> Result<(Vec<u8>, (u32, u32)), String> {
    let raster = rasterize(text, f32::from(max_edge), grow)?;
    let png = raster
        .encode_png()
        .map_err(|_| "Couldn't encode the SVG preview.")?;
    Ok((png, (raster.width(), raster.height())))
}

fn rasterize(text: &str, max_edge: f32, grow: bool) -> Result<tiny_skia::Pixmap, String> {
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
        if node.ancestors().take(MAX_DEPTH + 1).count() > MAX_DEPTH
            || node.attributes().len() > 64
            || (tag.name() == "style" && node.text().is_some_and(|text| text.len() > 8_192))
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
    let fits = f64::from(max_edge) / f64::from(size.width().max(size.height()));
    let scale = if grow { fits } else { fits.min(1.) };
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

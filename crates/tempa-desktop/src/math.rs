//! Typesets the LaTeX of replies and Markdown previews and draws it in the
//! colour and size of the text around it. `tempa_engine::math` finds it.
//!
//! The TeX comes from an agent: RaTeX stops nesting and macro expansion, the
//! size of the result is capped, and whatever fails shows as it was written.
//! Each formula is typeset once, away from the UI thread.

use std::borrow::Cow;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use crate::workspace::scrolls_sideways;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::text::{InlineElement, InlineRenderContext};
use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast::Node,
};
use gpui_kit::{
    AnyElement, App, Bounds, Element, ElementId, Global, GlobalElementId, Hsla, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, ParentElement as _, Pixels, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TransformationMatrix, Window, div, px, size,
};
use ratex_types::math_style::MathStyle;
use tempa_engine::math::{Formula, MAX_FORMULA, formula, hide};

const INLINE: &str = "tempa-math";
const BLOCK: &str = "tempa-math-block";
/// KaTeX sets formulas a little larger than the text.
const SCALE: f32 = 1.21;
/// SVG units in an em.
const EM: f64 = 40.;
/// Room around the box for ink that leans out of it, in SVG units.
const PAD: f64 = 2.;
/// The largest formula that is drawn, in em and in drawing items.
const MAX_WIDTH: f64 = 100.;
const MAX_HEIGHT: f64 = 60.;
/// In em², which bounds the picture that is made of it.
const MAX_AREA: f64 = 1_500.;
const MAX_ITEMS: usize = 4_000;
const MAX_SVG: usize = 1024 * 1024;
/// RaTeX recurses, and the background threads have small stacks.
const STACK: usize = 16 * 1024 * 1024;
/// How many formulas are kept before all of them go.
const KEPT: usize = 2_000;

struct Enabled(bool);

impl Global for Enabled {}

/// "Render math" in the settings.
pub(crate) fn set_enabled(on: bool, cx: &mut App) {
    cx.set_global(Enabled(on));
}

/// `text` as a Markdown view is to get it: with its formulas hidden from the
/// Markdown parser, when they are to be typeset.
// shortcut: looked through again each frame, which is linear and short for a
// reply; keep the result by its text if long ones ever show in a profile.
pub(crate) fn shown<'a>(text: &'a str, cx: &App) -> Cow<'a, str> {
    match cx.try_global::<Enabled>() {
        Some(Enabled(true)) => hide(text),
        _ => Cow::Borrowed(text),
    }
}

/// Teaches a Markdown view the formulas [`shown`] hid.
pub(crate) fn extend(extensions: MarkdownExtensions) -> MarkdownExtensions {
    extensions
        .plugin(InlineMath)
        .block_parser(|node, _| match node {
            Node::Math(math) => markdown_node(BLOCK, formula(&math.value)?).into(),
            _ => None,
        })
        .block_renderer(BLOCK, |node, _, cx| block(node, cx))
}

fn markdown_node(name: &'static str, formula: Formula) -> MarkdownNode {
    let source = SharedString::from(formula.source.clone());
    MarkdownNode::new(name, formula)
        .text(source.clone())
        .markdown(source.clone())
        .accessibility_label(source)
}

struct InlineMath;

impl MarkdownPlugin for InlineMath {
    fn name(&self) -> &str {
        INLINE
    }

    fn parse(&self, node: &Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::InlineMath(math) = node else {
            return None;
        };
        Some(markdown_node(INLINE, formula(&math.value)?))
    }

    /// Nothing until the formula is typeset, which shows the TeX as written.
    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let formula = node.data::<Formula>()?;
        let drawn = lookup(formula, cx)?;
        let font = context.font_size() * SCALE;
        let baseline = font * drawn.baseline;
        let element = named(node, formula)
            .child(Drawing {
                drawn,
                style: Some((font, context.text_style().color)),
            })
            .test_support();
        Some(InlineElement::new(element).with_baseline(baseline))
    }
}

/// The formula as assistive technology reads it: its TeX.
fn named(node: &MarkdownNode, formula: &Formula) -> gpui_kit::Stateful<gpui_kit::Div> {
    let at = node.source_range().map_or(0, |range| range.start);
    div()
        .id(("math", at))
        .role(Role::Image)
        .aria_label(formula.source.clone())
}

fn block(node: &MarkdownNode, cx: &mut App) -> AnyElement {
    let drawn = node
        .data::<Formula>()
        .and_then(|formula| Some((formula, lookup(formula, cx)?)));
    match drawn {
        Some((formula, drawn)) => named(node, formula)
            .w_full()
            .flex()
            .py_2()
            .overflow_x_scroll()
            .on_scroll(scrolls_sideways)
            // Centred, and from the start when it is too wide.
            .child(
                div()
                    .mx_auto()
                    .flex_none()
                    .child(Drawing { drawn, style: None }),
            )
            .test_support()
            .into_any_element(),
        None => div().child(node.as_text().to_owned()).into_any_element(),
    }
}

/// A typeset formula. Lengths are in em of its own font.
struct Typeset {
    /// Its name in the renderer's cache of drawn shapes.
    key: SharedString,
    svg: Vec<u8>,
    width: f32,
    height: f32,
    /// From the top to the baseline.
    baseline: f32,
}

type Cache = HashMap<(bool, String), Option<Option<Arc<Typeset>>>>;

/// By display style and TeX. `None` while it is being typeset.
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn cache() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The formula if it is ready; starts typesetting it if nobody has.
fn lookup(formula: &Formula, cx: &mut App) -> Option<Arc<Typeset>> {
    let key = (formula.display, formula.tex.clone());
    {
        let mut cache = cache();
        if let Some(found) = cache.get(&key) {
            return found.clone().flatten();
        }
        if cache.len() >= KEPT {
            cache.clear();
        }
        cache.insert(key.clone(), None);
    }
    let (display, tex) = key.clone();
    let work = cx.background_executor().spawn(async move {
        let worker = std::thread::Builder::new()
            .name("math".into())
            .stack_size(STACK)
            .spawn(move || typeset(&tex, display));
        worker.ok()?.join().ok()?
    });
    cx.spawn(async move |cx| {
        let done = work.await.map(Arc::new);
        cache().insert(key, Some(done));
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
    None
}

/// The formula as an SVG of glyph outlines, or nothing if it is not one, is too
/// big or makes the typesetter panic.
fn typeset(tex: &str, display: bool) -> Option<Typeset> {
    if tex.len() > MAX_FORMULA || tex.is_empty() {
        return None;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let nodes = ratex_parser::parse(tex).ok()?;
        let style = if display {
            MathStyle::Display
        } else {
            MathStyle::Text
        };
        let options = ratex_layout::LayoutOptions::default().with_style(style);
        let boxed = ratex_layout::layout(&nodes, &options);
        ratex_layout::validate_layout(&boxed).ok()?;
        let list = ratex_layout::to_display_list(&boxed);
        let (width, height) = (list.width, list.height + list.depth);
        let fits = |length: f64, most: f64| length.is_finite() && length > 0. && length <= most;
        if !fits(width, MAX_WIDTH)
            || !fits(height, MAX_HEIGHT)
            || width * height > MAX_AREA
            || list.items.len() > MAX_ITEMS
        {
            return None;
        }
        let svg = ratex_svg::render_to_svg(
            &list,
            &ratex_svg::SvgOptions {
                font_size: EM,
                padding: PAD,
                embed_glyphs: true,
                ..Default::default()
            },
        );
        let em = |units: f64| (units / EM) as f32;
        (svg.len() <= MAX_SVG).then(|| Typeset {
            key: format!("math:{}:{tex}", u8::from(display)).into(),
            svg: svg.into_bytes(),
            width: em(width * EM + 2. * PAD),
            height: em(height * EM + 2. * PAD),
            baseline: em(list.height * EM + PAD),
        })
    }))
    .ok()
    .flatten()
}

/// Paints a formula in one colour.
struct Drawing {
    drawn: Arc<Typeset>,
    /// Font size and colour; those of the text around it when `None`.
    style: Option<(Pixels, Hsla)>,
}

impl Element for Drawing {
    type RequestLayoutState = Hsla;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Hsla) {
        let (font, color) = self.style.unwrap_or_else(|| {
            let style = window.text_style();
            let font = style.font_size.to_pixels(window.rem_size());
            (font * SCALE, style.color)
        });
        let mut style = gpui_kit::Style::default();
        let box_size = size(font * self.drawn.width, font * self.drawn.height);
        style.size = box_size.map(|length: Pixels| px(f32::from(length)).into());
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), color)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Hsla,
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        color: &mut Hsla,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // shortcut: one colour, so `\color` does not show; draw the glyphs as
        // paths once someone needs it.
        if let Err(error) = window.paint_svg(
            bounds,
            self.drawn.key.clone(),
            Some(&self.drawn.svg),
            TransformationMatrix::unit(),
            *color,
            cx,
        ) {
            log::warn!("math: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::assistant_markdown;
    use gpui_kit::component::text::TextViewState;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Context, Entity, Render};

    struct Reply(Entity<TextViewState>);

    impl Render for Reply {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(500.)).child(assistant_markdown(&self.0, cx))
        }
    }

    #[gpui_kit::test]
    fn a_reply_draws_its_formulas_and_keeps_what_was_written(cx: &mut gpui_kit::TestAppContext) {
        let written = "It costs $5 and $10, `$x$` is code.\n\nSo \\(a^2\\) holds.\n\n\
                       $$\n\\frac{1}{2}\n$$\n\nBroken $\\nonsense$ stays.";
        cx.update(gpui_kit::init);
        for on in [false, true] {
            cx.update(|cx| set_enabled(on, cx));
            let state = cx.update(|cx| {
                let text = shown(written, cx).into_owned();
                cx.new(|cx| TextViewState::markdown(&text, cx))
            });
            let held = state.clone();
            let (_, view) = cx.add_window_view(move |_, _| Reply(held));
            // The first frame asks for the formulas, the next one has them.
            view.update(|window, app| window.render_frame(app));
            view.run_until_parked();
            view.update(|window, app| {
                window.render_frame(app);
                let text = state.read(app).rendered_text().as_str().to_owned();
                assert!(text.contains("It costs $5 and $10, $x$ is code."), "{text}");
                if on {
                    for tex in [
                        "\\(a^2\\)",
                        "$$\n\\frac{1}{2}\n$$",
                        "Broken $\\nonsense$ stays.",
                    ] {
                        assert!(text.contains(tex), "{tex} in {text}");
                    }
                }
                let at = |part: &str| {
                    let hidden = hide(written);
                    let found = hidden.find(part).unwrap();
                    ("math", found)
                };
                let drawn = |id| window.try_find(id).is_some_and(|el| el.visible());
                if on {
                    let hidden = hide(written);
                    let starts: Vec<usize> = hidden
                        .match_indices('\u{e000}')
                        .map(|(mark, _)| hidden[..mark].rfind('$').unwrap())
                        .collect();
                    assert_eq!(starts.len(), 3);
                    let inline = window.find(("math", starts[0])).bounds();
                    assert!(inline.size.width > px(10.) && inline.size.height < px(40.));
                    // The display block starts at its first fence.
                    let block = window.find(at("$$\n")).bounds();
                    assert!(block.size.height > inline.size.height, "{block:?}");
                    assert!(!drawn(("math", starts[2])), "broken TeX is not drawn");
                }
            });
        }
    }

    #[test]
    fn typesets_what_agents_write() {
        for (tex, display) in [
            ("x^2", false),
            (r"\frac{-b \pm \sqrt{b^2-4ac}}{2a}", true),
            (r"\sum_{i=1}^{n} (y_i - \hat{y}_i)^2", true),
            (r"\begin{aligned} a &= b \\ c &= d \end{aligned}", true),
            (r"\mathbb{R}^n \to \text{true}", false),
        ] {
            let drawn = typeset(tex, display).unwrap_or_else(|| panic!("{tex}"));
            let svg = std::str::from_utf8(&drawn.svg).unwrap();
            assert!(svg.contains("<path"), "{tex}");
            // Glyphs are outlines: the renderer needs no font.
            assert!(!svg.contains("<text"), "{tex}");
            resvg::usvg::Tree::from_data(&drawn.svg, &Default::default()).unwrap();
            assert!(drawn.baseline > 0. && drawn.baseline <= drawn.height);
        }
        let inline = typeset(r"\sum_{i}^{n}", false).unwrap();
        let block = typeset(r"\sum_{i}^{n}", true).unwrap();
        assert!(block.height > inline.height);
    }

    #[test]
    fn broken_and_hostile_tex_is_refused_soon() {
        let started = std::time::Instant::now();
        let deep = |open: &str, close: &str, n: usize| open.repeat(n) + "x" + &close.repeat(n);
        let bombs = [
            r"\frac{1".to_string(),
            r"\nonsense".to_string(),
            "x^x^x".to_string(),
            deep("{", "}", 900),
            deep(r"\sqrt{", "}", 300),
            deep(r"\left(", r"\right)", 140),
            deep("x_{", "}", 600),
            deep(r"\begin{matrix}", r"\end{matrix}", 60),
            r"\frac".repeat(390),
            r"\def\a{\a\a}\a".to_string(),
            r"\newcommand{\a}{\a}\a".to_string(),
            r"\rule{100000em}{100000em}".to_string(),
            r"\rule{70em}{50em}".to_string(),
            format!(r"\begin{{matrix}}{}\end{{matrix}}", r"a\\".repeat(600)),
            "x".repeat(MAX_FORMULA),
            "x".repeat(MAX_FORMULA + 1),
            r"\includegraphics{/etc/passwd}".to_string(),
            String::new(),
        ];
        for tex in &bombs {
            // As the app runs it: on a thread with a stack of its own.
            let tex = tex.clone();
            std::thread::Builder::new()
                .stack_size(STACK)
                .spawn(move || assert!(typeset(&tex, true).is_none(), "{tex:.60}"))
                .unwrap()
                .join()
                .unwrap();
        }
        // These may be drawn; they must end and not take the process down.
        for tex in [
            r"\def\a#1{#1#1}\a{\a{\a{\a{x}}}}",
            r"\href{file:///etc/passwd}{x}",
            r"\url{javascript:alert(1)}",
            "\u{202e}x\u{0}y",
        ] {
            typeset(tex, false);
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }
}

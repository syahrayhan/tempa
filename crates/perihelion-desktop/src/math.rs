//! Typesets the LaTeX of replies and Markdown previews and draws it in the
//! colour and size of the text around it. `perihelion_engine::math` finds it.
//!
//! The TeX comes from an agent: RaTeX stops nesting and macro expansion, the
//! size of the result is capped, only the glyphs of the bundled KaTeX fonts are
//! drawn, and whatever fails shows as it was written.
//!
//! Formulas become pictures away from the UI thread, one batch at a time, and
//! are kept within a budget of bytes and entries. What the last frame of a
//! window showed is never dropped for something else; what does not fit beside
//! it stays TeX.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use crate::workspace::scrolls_sideways;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::text::{InlineElement, InlineRenderContext};
use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast::Node,
};
use gpui_kit::{
    AnyElement, App, Bounds, Corners, DevicePixels, Element, ElementId, Global, GlobalElementId,
    Hsla, InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, ParentElement as _,
    Pixels, Position, RenderImage, Rgba, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, SvgRenderer, SvgSize, Window, WindowId, div, px, size,
};
use perihelion_engine::markdown_depth::{parsed_whole, shallow};
use perihelion_engine::math::{Formula, MAX_FORMULA, formula, hide_shallow};
use ratex_font::{FontId, katex_ttf_glyph_char};
use ratex_types::display_item::{DisplayItem, DisplayList};
use ratex_types::math_style::MathStyle;

const INLINE: &str = "perihelion-math";
const BLOCK: &str = "perihelion-math-block";
/// KaTeX sets formulas a little larger than the text.
const SCALE: f32 = 1.21;
/// SVG units in an em.
const EM: f64 = 40.;
/// Room around the box for ink that leans out of it, in SVG units.
const PAD: f64 = 2.;
/// The largest formula that is drawn, in em and in drawing items.
const MAX_WIDTH: f64 = 100.;
const MAX_HEIGHT: f64 = 50.;
/// In em², about twenty lines of an equation.
const MAX_AREA: f64 = 600.;
const MAX_ITEMS: usize = 4_000;
const MAX_SVG: usize = 1024 * 1024;
/// The largest picture, in bytes and along a side.
const MAX_PICTURE: usize = 8 * 1024 * 1024;
const MAX_SIDE: f32 = 8_192.;
/// The pictures and the entries that are kept.
const BUDGET: usize = 64 * 1024 * 1024;
const ENTRIES: usize = 2_000;
/// The most formulas of one batch, after which they show.
const BATCH: usize = 32;
/// RaTeX recurses, and the background threads have small stacks.
const STACK: usize = 16 * 1024 * 1024;
/// How much text [`shown`] remembers.
const REMEMBERED: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct Settings {
    enabled: bool,
    seen: RefCell<Seen>,
}

impl Global for Settings {}

/// What [`shown`] made of the texts it was asked about, oldest first out.
#[derive(Default)]
struct Seen {
    texts: HashMap<Rc<str>, Option<Rc<str>>>,
    order: VecDeque<Rc<str>>,
    bytes: usize,
}

/// "Render math" in the settings.
pub(crate) fn set_enabled(on: bool, cx: &mut App) {
    let settings = cx.default_global::<Settings>();
    if settings.enabled != on {
        settings.enabled = on;
        *settings.seen.get_mut() = Seen::default();
    }
}

/// `text` as a Markdown view is to get it: as one code block when it nests too
/// deeply for the view, else with its formulas hidden from the Markdown parser,
/// when they are to be typeset, and marked when the view must not append it to
/// what it has. Every text of an agent or another person goes through here, and
/// nothing may change what comes out of it. Looked through once per text, not
/// once per frame.
pub(crate) fn shown<'a>(text: &'a str, cx: &App) -> Cow<'a, str> {
    let Some(settings) = cx.try_global::<Settings>() else {
        return parsed_whole(shallow(text));
    };
    let mut seen = settings.seen.borrow_mut();
    let found = match seen.texts.get(text) {
        Some(found) => found.clone(),
        None => {
            let view = match shallow(text) {
                // What it let through, not `text`: it can have dropped a mark.
                Cow::Borrowed(let_through) if settings.enabled => hide_shallow(let_through),
                view => view,
            };
            let found = match parsed_whole(view) {
                Cow::Borrowed(same) if same == text => None,
                view => Some(Rc::<str>::from(view)),
            };
            // shortcut: each piece of a streaming reply is a text of its own
            // and stays until it is the oldest.
            let key: Rc<str> = text.into();
            seen.bytes += key.len() + found.as_ref().map_or(0, |f| f.len());
            seen.order.push_back(key.clone());
            seen.texts.insert(key, found.clone());
            while seen.bytes > REMEMBERED && seen.order.len() > 1 {
                let Some(old) = seen.order.pop_front() else {
                    break;
                };
                if let Some(value) = seen.texts.remove(&old) {
                    seen.bytes -= old.len() + value.map_or(0, |f| f.len());
                }
            }
            found
        }
    };
    match found {
        Some(hidden) => Cow::Owned(hidden.to_string()),
        None => Cow::Borrowed(text),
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

    /// Nothing until there is a picture, which shows the TeX as written.
    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let formula = node.data::<Formula>()?;
        let font = context.font_size() * SCALE;
        let color = context.text_style().color;
        let (_, dims) = picture(formula, font, color, window, cx)?;
        let element = named(node, formula)
            .child(Drawing::new(formula, Some((font, color))))
            .test_support();
        Some(InlineElement::new(element).with_baseline(font * dims.baseline))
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
    let Some(formula) = node.data::<Formula>() else {
        return div().child(node.as_text().to_owned()).into_any_element();
    };
    if has_picture(formula, cx) {
        named(node, formula)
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
                    .child(Drawing::new(formula, None)),
            )
            .test_support()
            .into_any_element()
    } else {
        // Only layout knows the size and colour of the text here, so an element
        // without a size asks for the picture.
        let probe = Drawing {
            probe: true,
            ..Drawing::new(formula, None)
        };
        div()
            .relative()
            .child(node.as_text().to_owned())
            .child(probe)
            .into_any_element()
    }
}

/// A formula's box. Lengths are in em of its own font.
#[derive(Clone, Copy, Default, Debug)]
struct Dims {
    width: f32,
    height: f32,
    /// From the top to the baseline.
    baseline: f32,
}

/// Display style and TeX.
type Key = (bool, String);

fn key(formula: &Formula) -> Key {
    (formula.display, formula.tex.clone())
}

enum State {
    /// In the queue, or being made.
    Pending,
    Ready(Arc<RenderImage>),
    /// Made, but the frame had no room for its bytes.
    Over(usize),
    Failed,
}

/// A formula in one size and colour.
struct Variant {
    /// Device pixels in an em, as bits, and the colour.
    px: u32,
    color: u32,
    state: State,
    dims: Dims,
    /// The last frame of each window that showed it.
    used: Vec<(WindowId, u64)>,
    stamp: u64,
}

struct Store {
    formulas: HashMap<Key, Vec<Variant>>,
    entries: usize,
    queue: VecDeque<(Key, u32, u32)>,
    working: bool,
    /// The number of the frame that is being drawn, or of the last one.
    frame: u64,
    /// The windows of the frame that is being drawn.
    drawing: Vec<WindowId>,
    /// The last whole frame of each window that had math.
    closed: HashMap<WindowId, u64>,
    stamp: u64,
    over: bool,
    /// The frame that is being drawn shows all there is.
    full: bool,
    max_entries: usize,
    max_bytes: usize,
    #[cfg(test)]
    made: usize,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            formulas: HashMap::new(),
            entries: 0,
            queue: VecDeque::new(),
            working: false,
            frame: 0,
            drawing: Vec::new(),
            closed: HashMap::new(),
            stamp: 0,
            over: false,
            full: false,
            max_entries: ENTRIES,
            max_bytes: BUDGET,
            #[cfg(test)]
            made: 0,
        }
    }
}

impl Global for Store {}

fn bytes(image: &RenderImage) -> usize {
    let size = image.size(0);
    size.width.0.max(0) as usize * size.height.0.max(0) as usize * 4
}

/// Whether the last frame of an open window, or the one being drawn, shows it.
fn pinned(
    used: &[(WindowId, u64)],
    closed: &HashMap<WindowId, u64>,
    live: &HashSet<WindowId>,
) -> bool {
    used.iter().any(|(window, frame)| {
        live.contains(window) && *frame >= closed.get(window).copied().unwrap_or(0)
    })
}

impl Store {
    fn total(&self) -> usize {
        (self.formulas.values().flatten())
            .filter_map(|v| match &v.state {
                State::Ready(image) => Some(bytes(image)),
                _ => None,
            })
            .sum()
    }

    fn find(&mut self, key: &Key, px: u32, color: u32) -> Option<&mut Variant> {
        (self.formulas.get_mut(key)?.iter_mut()).find(|v| v.px == px && v.color == color)
    }

    /// The entries that no window shows.
    fn unused(&self, live: &HashSet<WindowId>) -> impl Iterator<Item = (&Key, &Variant)> {
        (self.formulas.iter())
            .flat_map(|(key, variants)| variants.iter().map(move |v| (key, v)))
            .filter(|(_, v)| !pinned(&v.used, &self.closed, live))
    }

    /// Takes out the picture used longest ago that no window shows.
    fn evict(&mut self, live: &HashSet<WindowId>) -> Option<Arc<RenderImage>> {
        let (key, px, color) = (self.unused(live))
            .filter(|(_, v)| matches!(v.state, State::Ready(_)))
            .min_by_key(|(_, v)| v.stamp)
            .map(|(key, v)| (key.clone(), v.px, v.color))?;
        match self.remove(&key, px, color)?.state {
            State::Ready(image) => Some(image),
            _ => None,
        }
    }

    /// Takes out some entries that no window shows, those used longest ago
    /// first. Several at once, as each look goes through them all.
    fn make_room(&mut self, live: &HashSet<WindowId>) -> Vec<Variant> {
        let mut old: Vec<_> = (self.unused(live))
            .map(|(key, v)| (v.stamp, key.clone(), v.px, v.color))
            .collect();
        old.sort_unstable_by_key(|(stamp, ..)| *stamp);
        old.truncate((self.max_entries / 8).max(1));
        (old.into_iter())
            .filter_map(|(_, key, px, color)| self.remove(&key, px, color))
            .collect()
    }

    fn remove(&mut self, key: &Key, px: u32, color: u32) -> Option<Variant> {
        let variants = self.formulas.get_mut(key)?;
        let at = variants
            .iter()
            .position(|v| v.px == px && v.color == color)?;
        let removed = variants.remove(at);
        self.entries -= 1;
        if variants.is_empty() {
            self.formulas.remove(key);
        }
        Some(removed)
    }
}

fn live(cx: &App) -> HashSet<WindowId> {
    cx.windows().iter().map(|w| w.window_id()).collect()
}

/// Ends the frames that are being drawn, and asks again for what had no room
/// if it has now.
fn close_frame(cx: &mut App) {
    let live = live(cx);
    let store = cx.default_global::<Store>();
    for window in std::mem::take(&mut store.drawing) {
        store.closed.insert(window, store.frame);
    }
    // What the frame before showed may have to go for what this one shows.
    let again = std::mem::take(&mut store.full) && store.unused(&live).next().is_some();
    if again {
        cx.refresh_windows();
    }
    let store = cx.global_mut::<Store>();
    if !std::mem::take(&mut store.over) {
        return;
    }
    let mut taken: usize = (store.formulas.values().flatten())
        .filter(|v| pinned(&v.used, &store.closed, &live))
        .filter_map(|v| match &v.state {
            State::Ready(image) => Some(bytes(image)),
            _ => None,
        })
        .sum();
    for (key, variants) in &mut store.formulas {
        for v in variants {
            let State::Over(size) = v.state else {
                continue;
            };
            store.over = true;
            if pinned(&v.used, &store.closed, &live) && taken + size <= store.max_bytes {
                taken += size;
                v.state = State::Pending;
                store.queue.push_back((key.clone(), v.px, v.color));
            }
        }
    }
    work(cx);
}

/// The picture of `formula` for a font of `font` in `color`, or one in another
/// size or colour to stand in while it is made, and the formula's box. Asks for
/// the picture if nobody has. Nothing when there is no picture to show.
fn picture(
    formula: &Formula,
    font: Pixels,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Arc<RenderImage>, Dims)> {
    let id = window.window_handle().window_id();
    let key = key(formula);
    let px = (f32::from(font) * window.scale_factor()).to_bits();
    let rgba = Rgba::from(color);
    let byte = |channel: f32| (channel.clamp(0., 1.) * 255.).round() as u8;
    let color = u32::from_be_bytes([byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a)]);

    let store = cx.default_global::<Store>();
    let first = store.drawing.is_empty();
    if first {
        store.frame += 1;
    }
    if !store.drawing.contains(&id) {
        store.drawing.push(id);
    }
    if first {
        cx.defer(close_frame);
    }

    let store = cx.default_global::<Store>();
    store.stamp += 1;
    let (frame, stamp) = (store.frame, store.stamp);
    let used = |v: &mut Variant| {
        v.stamp = stamp;
        match v.used.iter_mut().find(|(window, _)| *window == id) {
            Some(last) => last.1 = frame,
            None => v.used.push((id, frame)),
        }
    };
    if let Some(v) = store.find(&key, px, color) {
        used(v);
        if let State::Ready(image) = &v.state {
            return Some((image.clone(), v.dims));
        }
    } else {
        if store.entries >= store.max_entries && !store.full {
            let live = live(cx);
            let old = cx.global_mut::<Store>().make_room(&live);
            cx.global_mut::<Store>().full = old.is_empty();
            for v in old {
                if let State::Ready(image) = v.state {
                    let _ = window.drop_image(image);
                }
            }
        }
        let store = cx.global_mut::<Store>();
        if store.entries < store.max_entries {
            let mut v = Variant {
                px,
                color,
                state: State::Pending,
                dims: Dims::default(),
                used: Vec::new(),
                stamp,
            };
            used(&mut v);
            store.formulas.entry(key.clone()).or_default().push(v);
            store.entries += 1;
            store.queue.push_back((key.clone(), px, color));
            work(cx);
        }
    }
    // The one in another size or colour that was shown last. It goes after all
    // that nobody shows, but does go: it must not keep the right one out.
    let old = (cx.global_mut::<Store>().formulas.get_mut(&key)?.iter_mut())
        .filter(|v| matches!(v.state, State::Ready(_)))
        .max_by_key(|v| v.stamp)?;
    old.stamp = stamp;
    match &old.state {
        State::Ready(image) => Some((image.clone(), old.dims)),
        _ => None,
    }
}

fn has_picture(formula: &Formula, cx: &App) -> bool {
    (cx.try_global::<Store>())
        .and_then(|store| store.formulas.get(&key(formula)))
        .is_some_and(|variants| variants.iter().any(|v| matches!(v.state, State::Ready(_))))
}

/// Makes the queued pictures, a batch at a time, if nobody does.
fn work(cx: &mut App) {
    let store = cx.default_global::<Store>();
    if store.working || store.queue.is_empty() {
        return;
    }
    store.working = true;
    let renderer = cx.svg_renderer();
    cx.spawn(async move |cx| {
        loop {
            let batch = cx.update(next_batch);
            if batch.is_empty() {
                break;
            }
            let renderer = renderer.clone();
            let made = cx
                .background_executor()
                .spawn(async move { make(batch, renderer) })
                .await;
            cx.update(|cx| {
                for (job, picture) in made {
                    keep(job, picture, cx);
                }
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

/// The next formulas that are still shown. Those that are not are forgotten.
fn next_batch(cx: &mut App) -> Vec<(Key, u32, u32)> {
    let live = live(cx);
    let store = cx.default_global::<Store>();
    let mut batch = Vec::new();
    while batch.len() < BATCH {
        let Some((key, px, color)) = store.queue.pop_front() else {
            break;
        };
        let closed = &store.closed;
        let wanted = (store.formulas.get(&key))
            .and_then(|variants| variants.iter().find(|v| v.px == px && v.color == color))
            .map(|v| pinned(&v.used, closed, &live));
        match wanted {
            Some(true) => batch.push((key, px, color)),
            Some(false) => {
                store.remove(&key, px, color);
            }
            None => {}
        }
    }
    store.working = !batch.is_empty();
    batch
}

type Job = (Key, u32, u32);
type Made = Option<(Dims, Arc<RenderImage>)>;

/// Makes the pictures on a thread with room for RaTeX's recursion.
fn make(batch: Vec<Job>, renderer: SvgRenderer) -> Vec<(Job, Made)> {
    let jobs = batch.clone();
    let worker = std::thread::Builder::new()
        .name("math".into())
        .stack_size(STACK)
        .spawn(move || {
            (jobs.into_iter())
                .map(|job| {
                    let ((display, tex), px, color) = &job;
                    let made = catch_unwind(AssertUnwindSafe(|| {
                        render(tex, *display, f32::from_bits(*px), *color, &renderer)
                    }))
                    .ok()
                    .flatten();
                    (job, made)
                })
                .collect()
        });
    (worker.ok())
        .and_then(|worker| worker.join().ok())
        .unwrap_or_else(|| batch.into_iter().map(|job| (job, None)).collect())
}

/// Keeps what was made for a job, within the budget.
fn keep((key, px, color): Job, made: Made, cx: &mut App) {
    let live = live(cx);
    let store = cx.default_global::<Store>();
    #[cfg(test)]
    {
        store.made += 1;
    }
    if store.find(&key, px, color).is_none() {
        return;
    }
    let mut dropped = Vec::new();
    let state = match made {
        None => (State::Failed, Dims::default()),
        Some((dims, image)) => {
            let size = bytes(&image);
            let mut total = store.total();
            while total + size > store.max_bytes {
                let Some(old) = store.evict(&live) else {
                    break;
                };
                total -= bytes(&old);
                dropped.push(old);
            }
            if total + size > store.max_bytes {
                store.over = true;
                (State::Over(size), dims)
            } else {
                (State::Ready(image), dims)
            }
        }
    };
    if let Some(v) = store.find(&key, px, color) {
        (v.state, v.dims) = state;
    }
    for image in dropped {
        cx.drop_image(image, None);
    }
}

/// Whether every glyph is in the bundled KaTeX font it is drawn with. RaTeX
/// reads the system's fonts for any other, an emoji's being hundreds of
/// megabytes. Spaces draw nothing and are taken out.
fn bundled(list: &mut DisplayList) -> bool {
    list.items.retain(|item| {
        !matches!(item, DisplayItem::GlyphPath { char_code, .. }
            if char::from_u32(*char_code).is_some_and(char::is_whitespace))
    });
    let mut fonts = HashMap::new();
    list.items.iter().all(|item| {
        let DisplayItem::GlyphPath {
            font, char_code, ..
        } = item
        else {
            return true;
        };
        let id = FontId::parse(font).unwrap_or(FontId::MainRegular);
        let data = fonts
            .entry(id.as_str())
            .or_insert_with(|| ratex_katex_fonts::ttf_bytes(&format!("KaTeX_{}.ttf", id.as_str())));
        let ch = katex_ttf_glyph_char(id, *char_code);
        let face = data
            .as_deref()
            .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
        face.and_then(|face| face.glyph_bounding_box(face.glyph_index(ch)?))
            .is_some()
    })
}

/// The formula as an SVG of glyph outlines in `color`, or nothing if it is not
/// one or is too big.
fn typeset(tex: &str, display: bool, color: u32) -> Option<(Dims, String)> {
    if tex.len() > MAX_FORMULA || tex.is_empty() {
        return None;
    }
    let nodes = ratex_parser::parse(tex).ok()?;
    let style = if display {
        MathStyle::Display
    } else {
        MathStyle::Text
    };
    let [r, g, b, a] = color.to_be_bytes().map(|c| f32::from(c) / 255.);
    let options = ratex_layout::LayoutOptions::default()
        .with_style(style)
        .with_color(ratex_types::color::Color::new(r, g, b, a));
    let boxed = ratex_layout::layout(&nodes, &options);
    ratex_layout::validate_layout(&boxed).ok()?;
    let mut list = ratex_layout::to_display_list(&boxed);
    let (width, height) = (list.width, list.height + list.depth);
    let fits = |length: f64, most: f64| length.is_finite() && length > 0. && length <= most;
    if !fits(width, MAX_WIDTH)
        || !fits(height, MAX_HEIGHT)
        || width * height > MAX_AREA
        || list.items.len() > MAX_ITEMS
        || !bundled(&mut list)
    {
        return None;
    }
    let svg = ratex_svg::render_to_svg_with_color_syntax(
        &list,
        &ratex_svg::SvgOptions {
            font_size: EM,
            padding: PAD,
            embed_glyphs: true,
            ..Default::default()
        },
        ratex_svg::SvgColorSyntax::Rgb,
    );
    let em = |units: f64| (units / EM) as f32;
    let dims = Dims {
        width: em(width * EM + 2. * PAD),
        height: em(height * EM + 2. * PAD),
        baseline: em(list.height * EM + PAD),
    };
    (svg.len() <= MAX_SVG).then_some((dims, svg))
}

/// The picture of the formula at `px` device pixels in an em.
fn render(tex: &str, display: bool, px: f32, color: u32, renderer: &SvgRenderer) -> Made {
    let (dims, svg) = typeset(tex, display, color)?;
    let (width, height) = ((dims.width * px).ceil(), (dims.height * px).ceil());
    let fits = |side: f32| (1. ..=MAX_SIDE).contains(&side);
    if !fits(width) || !fits(height) || width as usize * height as usize * 4 > MAX_PICTURE {
        return None;
    }
    let parsed = renderer.parse_svg(svg.as_bytes()).ok()?;
    let exact = size(DevicePixels(width as i32), DevicePixels(height as i32));
    let image = renderer
        .render_parsed(&parsed, SvgSize::ExactSize(exact))
        .ok()?;
    Some((dims, image))
}

/// Paints the picture of a formula.
struct Drawing {
    formula: Formula,
    /// Font size and colour; those of the text around it when `None`.
    style: Option<(Pixels, Hsla)>,
    /// Only asks for the picture: no size, nothing painted.
    probe: bool,
}

impl Drawing {
    fn new(formula: &Formula, style: Option<(Pixels, Hsla)>) -> Self {
        Self {
            formula: formula.clone(),
            style,
            probe: false,
        }
    }
}

impl Element for Drawing {
    type RequestLayoutState = Option<Arc<RenderImage>>;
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
    ) -> (LayoutId, Self::RequestLayoutState) {
        let (font, color) = self.style.unwrap_or_else(|| {
            let style = window.text_style();
            let font = style.font_size.to_pixels(window.rem_size());
            (font * SCALE, style.color)
        });
        let found = picture(&self.formula, font, color, window, cx);
        let mut style = gpui_kit::Style::default();
        let mut image = None;
        if self.probe {
            style.position = Position::Absolute;
        } else if let Some((found, dims)) = found {
            let box_size = size(font * dims.width, font * dims.height);
            style.size = box_size.map(|length: Pixels| px(f32::from(length)).into());
            style.flex_shrink = 0.;
            image = Some(found);
        }
        (window.request_layout(style, [], cx), image)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        mut bounds: Bounds<Pixels>,
        image: &mut Self::RequestLayoutState,
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(image) = image.clone() else {
            return;
        };
        // Its own pixels, unless it stands in for another size.
        let native = image
            .size(0)
            .map(|side| px(side.0 as f32 / window.scale_factor()));
        let near = |a: Pixels, b: Pixels| (a - b).abs() < px(1.);
        if near(native.width, bounds.size.width) && near(native.height, bounds.size.height) {
            bounds.size = native;
        }
        if let Err(error) = window.paint_image(bounds, bounds, Corners::default(), image, 0, false)
        {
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
    use perihelion_engine::math::hide;

    struct Reply(Entity<TextViewState>);

    impl Render for Reply {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(500.)).child(assistant_markdown(&self.0, cx))
        }
    }

    #[gpui_kit::test]
    fn a_reply_draws_its_formulas_and_keeps_what_was_written(cx: &mut gpui_kit::TestAppContext) {
        let written = "It costs $5 and $10, `$x$` is code.\n\nSo \\(a^2\\) holds.\n\n\
                       $$\n\\frac{1}{2}\n$$\n\nBroken $\\nonsense$ stays.\n\n\\(p\\)\\(q\\)";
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
                        // Nothing is put between two that touch.
                        "\\(p\\)\\(q\\)",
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
                    assert_eq!(starts.len(), 5);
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

    #[gpui_kit::test]
    fn deeply_nested_markdown_is_drawn_as_one_code_block(cx: &mut gpui_kit::TestAppContext) {
        let many = |part: &str| part.repeat(10_000);
        let third = |part: &str| part.repeat(3_334);
        // Tags that pair across the dollar signs of a formula.
        let across = |open: &str, close: &str| {
            let (b, end) = ("<b>".repeat(900), "</b>".repeat(900));
            format!("a {open}{b}x $ {end}y${close}")
        };
        // The minifier drops what splits a name from its `<`.
        let split = |within: &str, by: &str| {
            let tags = format!("<{by}div>").repeat(5_000);
            format!("<div>\n<{within}><style>{tags}x")
        };
        let texts = [
            many("> ") + "x",
            many("- ") + "x",
            many("1. ") + "x",
            (0..200).map(|i| "  ".repeat(i) + "- x\n").collect(),
            many("*a ") + &many("a* "),
            many("**a ") + &many("a** "),
            many("_a ") + &many("a_ "),
            many("~~a ") + &many("a~~ "),
            many("<div>") + "x" + &many("</div>"),
            "a ".to_owned() + &many("<b>") + "x" + &many("</b>"),
            many("<ul><li>") + "x",
            many("[^a]: ") + "x",
            third("> - ") + &third("*a ") + &third("a* "),
            "> ".repeat(5_000) + &"<div>".repeat(5_000),
            third("*a ") + &third("<b>b ") + &third("c</b> a* "),
            "- > ~~~\n".to_owned() + &many("> ") + "x",
            "<div>".to_owned() + &many("<br:x>"),
            "<div>".to_owned() + &many("<div>a</div:x>"),
            "<div>".to_owned() + &many("<div>a<?x </div>"),
            "<div><svg>".to_owned() + &many("<td>"),
            "a ".to_owned() + &many("<b-x>") + "x" + &many("</b-x>"),
            many("[^a\\]b]: ") + "x",
            // The minifier writes the value without quotes.
            format!("<div x={}>a</div>", many("&lt;div&gt;")),
            across("", ""),
            across("*", "*"),
            across("~~", "~~"),
            across("[", "](u)"),
            across("\n~~~\n~~~\n", ""),
            split("svg", "</x>"),
            split("svg", "<!---->"),
            split("svg", "<?x>"),
            split("svg", "<![CDATA[]]>"),
            split("math", "</x>"),
            // The link is copied into every paragraph, its value with it.
            format!(
                "<p><a x=\"{}\">{}",
                "<li><dd>".repeat(12),
                "<p>x".repeat(50)
            ),
        ];
        cx.update(gpui_kit::init);
        cx.update(|cx| set_enabled(true, cx));
        for text in texts {
            let written = format!("$x$\n\n{text}");
            let (state, view) = draw(&written, 2, cx);
            view.update(|window, app| {
                let drawn = state.read(app).rendered_text().as_str().to_owned();
                // As it was written: the dollar signs and every marker.
                assert!(drawn.starts_with(&written[..40]), "{:?}", &written[..40]);
                window.remove_window();
            });
        }
    }

    /// Without their formulas these would nest, which the text as written
    /// does not.
    #[gpui_kit::test]
    fn hiding_a_formula_does_not_let_depth_through(cx: &mut gpui_kit::TestAppContext) {
        let stars = "*a ".repeat(400) + &"a* ".repeat(400);
        let quotes = "> ".repeat(400) + "x";
        cx.update(gpui_kit::init);
        cx.update(|cx| set_enabled(true, cx));
        for text in [
            format!("\\[\nx\n```\n\\]\n{stars}"),
            format!("$$x\n~~~\ny$$\n{stars}"),
            format!("\\[\n<!--\n\\]\n{stars}"),
            format!("\\[\nx\n```\n\\]\n{quotes}"),
            format!("$$\n<pre>\n$$\n{}", "<div>".repeat(400)),
        ] {
            let (_, view) = draw(&text, 2, cx);
            view.update(|window, _| window.remove_window());
        }
    }

    /// Gives the view each of `pieces` of a reply in turn, as the app does.
    fn stream(text: &str, cuts: &[usize], cx: &mut gpui_kit::TestAppContext) {
        let mut ends: Vec<usize> = cuts.to_vec();
        ends.push(text.len());
        ends.sort_unstable();
        let (state, view) = draw(&text[..ends[0]], 1, cx);
        for end in ends {
            view.update(|_, app| {
                let piece = shown(&text[..end], app).into_owned();
                state.update(app, |state, cx| state.set_text(&piece, cx));
            });
            redraw(2, view);
        }
        view.update(|window, _| window.remove_window());
    }

    #[gpui_kit::test]
    fn a_streamed_reply_never_nests_deeper_than_a_whole_one(cx: &mut gpui_kit::TestAppContext) {
        let stars = "*a ".repeat(400) + &"a* ".repeat(400);
        let quotes = "> ".repeat(400) + "x";
        cx.update(gpui_kit::init);
        cx.update(|cx| set_enabled(true, cx));
        // Each is cut where its second piece alone would nest.
        for (first, rest) in [
            ("[a]: u\n\"x", format!(" {stars}\"\n")),
            ("    ", quotes.clone()),
            ("\n\n    ", quotes.clone()),
            ("<!-- a -->\n\n    ", quotes.clone()),
            ("<div>\n\n```\n", format!("{quotes}\n```")),
            ("```\n", format!("{quotes}\n```")),
            ("\u{feff}\t```\n", quotes.clone()),
            ("\u{feff}$$\n", quotes.clone()),
            ("- a\n  ```\n", format!("  {quotes}\n  ```")),
            ("a\n\n\u{feff}<div>", format!("\n```\n\n{quotes}\n")),
            ("    a", format!("{}x", "- ".repeat(400))),
            ("[a]: u\n\"", format!("{}\"", "<b>".repeat(400))),
        ] {
            let text = first.to_owned() + &rest;
            stream(&text, &[first.len()], cx);
        }
        const PARTS: &[&str] = &[
            "a", " ", "    ", "\n", "\n\n", "\"", "[a]: u", "```\n", "~~~\n", "<!--", "-->",
            "<div>", "</div>", "$$", "\\[", "\\]", "`", "<a x=\"", "\">", "|", "# ", "\t",
            "\u{feff}", "- a\n", "  ```\n", "  ", "$$\n",
        ];
        const DEEP: &[&str] = &["> ", "- ", "*a ", "<b>", "<div>", "[^a]: "];
        let mut seed = 0x6c62_272e_07bb_0142_u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for _ in 0..300 {
            let mut some = |most: usize| -> String {
                (0..next(most)).map(|_| PARTS[next(PARTS.len())]).collect()
            };
            let (before, between, after) = (some(6), some(3), some(4));
            let deep = DEEP[next(DEEP.len())];
            let text = before.clone() + &between + &deep.repeat(150 + next(150)) + "x" + &after;
            let at = |place: usize| {
                let mut place = place.min(text.len());
                while !text.is_char_boundary(place) {
                    place -= 1;
                }
                place
            };
            // One cut where the run starts, two anywhere.
            let cuts = [
                at(before.len() + between.len()),
                at(next(text.len())),
                at(next(text.len())),
            ];
            stream(&text, &cuts, cx);
        }
    }

    /// Nothing here trusts the count: a deep text that gets through aborts.
    #[gpui_kit::test]
    fn what_is_let_through_can_be_drawn(cx: &mut gpui_kit::TestAppContext) {
        const KINDS: &[(&str, &str)] = &[
            ("> ", ""),
            ("- ", ""),
            ("*a ", " a*"),
            ("**a ", " a**"),
            ("~~a ", " a~~"),
            ("<b>", "</b>"),
            ("<div>", "</div>"),
            ("<li><dd>", ""),
            ("<td>", ""),
            ("<</x>div>", ""),
            ("&lt;i&gt;", ""),
            ("[^a]: ", ""),
        ];
        const PARTS: &[&str] = &[
            "a", " ", "\n", "\n\n", "$ ", " $", "$$", "`", "```\n", "[", "](u)", "<", "</x>",
            "<style>", "<svg>", "<math>", "<div>", "<!--", "-->", "<a x=", "\">", "> ", "- ", "*",
            "|", "\\", "# ",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        cx.update(gpui_kit::init);
        let mut drawn = 0;
        for _ in 0..300 {
            let (open, close) = KINDS[next(KINDS.len())];
            let levels = 150 + next(300);
            let mut part = || match next(3) {
                0 => PARTS[next(PARTS.len())],
                _ => "",
            };
            let (before, between, after) = (part(), part(), part());
            let within = part();
            let mut text = before.to_owned() + part() + &open.repeat(levels / 2) + within;
            text += &open.repeat(levels / 2);
            text = text + between + "a" + &close.repeat(levels) + after;
            if !matches!(shallow(&text), Cow::Borrowed(_)) {
                continue;
            }
            drawn += 1;
            let (_, view) = draw(&text, 1, cx);
            view.update(|window, _| window.remove_window());
        }
        assert!(drawn > 10, "only {drawn} texts got through");
    }

    const BLACK: u32 = 0x0000_00ff;

    /// Draws `written`, and lets the pictures be made, `frames` times.
    fn draw<'a>(
        written: &str,
        frames: usize,
        cx: &'a mut gpui_kit::TestAppContext,
    ) -> (Entity<TextViewState>, &'a mut gpui_kit::VisualTestContext) {
        let state = cx.update(|cx| {
            let text = shown(written, cx).into_owned();
            cx.new(|cx| TextViewState::markdown(&text, cx))
        });
        let held = state.clone();
        let (_, view) = cx.add_window_view(move |_, _| Reply(held));
        redraw(frames, view);
        (state, view)
    }

    fn redraw(frames: usize, view: &mut gpui_kit::VisualTestContext) {
        for _ in 0..frames {
            view.update(|window, app| window.render_frame(app));
            view.run_until_parked();
        }
    }

    /// How many pictures were made, and how many are held.
    fn counts(view: &mut gpui_kit::VisualTestContext) -> (usize, usize) {
        view.update(|_, app| {
            let store = app.global::<Store>();
            let ready = (store.formulas.values().flatten())
                .filter(|v| matches!(v.state, State::Ready(_)))
                .count();
            (store.made, ready)
        })
    }

    fn many(count: usize) -> String {
        (0..count).map(|n| format!("$x_{{{n}}}$\n\n")).collect()
    }

    fn enabled(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| set_enabled(true, cx));
    }

    #[gpui_kit::test]
    fn more_formulas_than_are_kept_are_made_once(cx: &mut gpui_kit::TestAppContext) {
        enabled(cx);
        cx.update(|cx| cx.default_global::<Store>().max_entries = 20);
        let (_, view) = draw(&many(23), 4, cx);
        assert_eq!(counts(view), (20, 20));
        redraw(4, view);
        assert_eq!(counts(view), (20, 20), "no frame starts work again");
    }

    #[gpui_kit::test]
    fn formulas_past_the_byte_budget_stay_tex(cx: &mut gpui_kit::TestAppContext) {
        enabled(cx);
        // Room for a few small formulas.
        cx.update(|cx| cx.default_global::<Store>().max_bytes = 16 * 1024);
        let (state, view) = draw(&many(12), 4, cx);
        let (made, ready) = counts(view);
        assert!(made == 12 && ready > 0 && ready < 12, "{made} {ready}");
        redraw(4, view);
        assert_eq!(counts(view), (made, ready), "no frame starts work again");
        view.update(|_, app| assert!(app.global::<Store>().total() <= 16 * 1024));
        // Alone on the screen, one that had no room has it.
        let left_out = |app: &App| {
            (app.global::<Store>().formulas.iter())
                .find(|(_, variants)| matches!(variants[0].state, State::Over(_)))
                .map(|((_, tex), _)| tex.clone())
        };
        view.update(|_, app| {
            let tex = left_out(app).unwrap();
            let text = shown(&format!("${tex}$"), app).into_owned();
            state.update(app, |state, cx| state.set_text(&text, cx));
        });
        view.run_until_parked();
        redraw(4, view);
        assert_eq!(counts(view).0, made + 1);
        view.update(|_, app| {
            let store = app.global::<Store>();
            let shown = (store.formulas.values().flatten())
                .filter(|v| pinned(&v.used, &store.closed, &live(app)))
                .collect::<Vec<_>>();
            assert!(matches!(shown[..], [v] if matches!(v.state, State::Ready(_))));
        });
    }

    #[gpui_kit::test]
    fn what_no_window_shows_makes_room(cx: &mut gpui_kit::TestAppContext) {
        enabled(cx);
        cx.update(|cx| cx.default_global::<Store>().max_entries = 3);
        let (state, view) = draw("$a$ $b$ $c$", 3, cx);
        view.update(|_, app| {
            let text = shown("$d$ $e$ $f$", app).into_owned();
            state.update(app, |state, cx| state.set_text(&text, cx));
        });
        view.run_until_parked();
        redraw(4, view);
        view.update(|_, app| {
            let mut kept: Vec<_> = (app.global::<Store>().formulas.keys())
                .map(|(_, tex)| tex.clone())
                .collect();
            kept.sort();
            assert_eq!(kept, ["d", "e", "f"]);
        });
    }

    #[gpui_kit::test]
    fn what_the_last_frame_showed_makes_room_too(cx: &mut gpui_kit::TestAppContext) {
        enabled(cx);
        cx.update(|cx| cx.default_global::<Store>().max_entries = 20);
        let (state, view) = draw(&many(20), 3, cx);
        view.update(|window, app| {
            let other: String = (0..30).map(|n| format!("$y_{{{n}}}$\n\n")).collect();
            let text = shown(&other, app).into_owned();
            state.update(app, |state, cx| state.set_text(&text, cx));
            // All places are taken, which is found out once a frame.
            window.render_frame(app);
            let store = app.global::<Store>();
            assert!(store.full && store.entries == 20);
        });
        // The window asks for the next frames itself.
        view.run_until_parked();
        view.update(|_, app| {
            let store = app.global::<Store>();
            assert!(!store.full && store.entries == 20);
            assert!(store.formulas.keys().all(|(_, tex)| tex.starts_with('y')));
        });
    }

    #[gpui_kit::test]
    fn the_size_shown_last_stands_in_until_the_new_one_is_made(cx: &mut gpui_kit::TestAppContext) {
        enabled(cx);
        let (_, view) = draw("$a$ $b$", 3, cx);
        view.update(|window, app| {
            let formula = formula(hide("$a$").trim_matches('$')).unwrap();
            let before = app.global::<Store>().stamp;
            assert!(picture(&formula, px(40.), Hsla::black(), window, app).is_some());
            let live = live(app);
            let store = app.global_mut::<Store>();
            store.closed.clear();
            store.max_bytes = 0;
            let old = store.formulas[&key(&formula)]
                .iter()
                .find(|v| matches!(v.state, State::Ready(_)))
                .unwrap();
            assert!(old.stamp > before);
            // Shown by no frame since, it goes, after the other.
            store.frame += 1;
            let window = window.window_handle().window_id();
            store.closed.insert(window, store.frame);
            assert!(store.evict(&live).is_some());
            assert!(has_picture(&formula, app));
            assert!(app.global_mut::<Store>().evict(&live).is_some());
            assert!(!has_picture(&formula, app));
        });
    }

    #[gpui_kit::test]
    fn a_text_is_looked_through_once(cx: &mut gpui_kit::TestAppContext) {
        enabled(cx);
        cx.update(|cx| {
            for _ in 0..3 {
                assert_ne!(shown("$a$", cx), "$a$");
                assert!(matches!(shown("plain", cx), Cow::Borrowed(_)));
            }
            let settings = cx.global::<Settings>();
            assert_eq!(settings.seen.borrow().texts.len(), 2);
        });
    }

    #[gpui_kit::test]
    fn a_failed_formula_is_one_without_a_picture(cx: &mut gpui_kit::TestAppContext) {
        enabled(cx);
        let renderer = cx.update(|cx| cx.svg_renderer());
        // Control characters, which no SVG can hold, and glyphs that only a
        // system font has.
        for tex in [
            r"\char",
            r"\char0",
            r"\text{a\char1 b}",
            "\\text{\u{1f600}}",
            "\\text{\u{6f22}}",
            r"\rule{38em}{38em}",
        ] {
            assert!(render(tex, false, 34., BLACK, &renderer).is_none(), "{tex}");
        }
        for tex in [
            r"\text{a b}~c",
            r"a\ b\quad c\,d",
            r"\left\{ \sqrt{\dfrac{a}{b}} \right.",
        ] {
            assert!(render(tex, true, 34., BLACK, &renderer).is_some(), "{tex}");
        }
        // Its own colour beside the text's.
        let (_, image) = render(
            r"\rule{1em}{1em}\color{red}\rule{1em}{1em}",
            false,
            34.,
            BLACK,
            &renderer,
        )
        .unwrap();
        let pixels = image.as_bytes(0).unwrap();
        // BGRA.
        let has = |colour: [u8; 4]| pixels.as_chunks::<4>().0.contains(&colour);
        assert!(has([0, 0, 0, 255]) && has([0, 0, 255, 255]));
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
            let (dims, svg) = typeset(tex, display, BLACK).unwrap_or_else(|| panic!("{tex}"));
            assert!(svg.contains("<path"), "{tex}");
            // Glyphs are outlines: the renderer needs no font.
            assert!(!svg.contains("<text"), "{tex}");
            resvg::usvg::Tree::from_data(svg.as_bytes(), &Default::default()).unwrap();
            assert!(dims.baseline > 0. && dims.baseline <= dims.height);
        }
        let (inline, _) = typeset(r"\sum_{i}^{n}", false, BLACK).unwrap();
        let (block, _) = typeset(r"\sum_{i}^{n}", true, BLACK).unwrap();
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
                .spawn(move || assert!(typeset(&tex, true, BLACK).is_none(), "{tex:.60}"))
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
            typeset(tex, false, BLACK);
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }
}

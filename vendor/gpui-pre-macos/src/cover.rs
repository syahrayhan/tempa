//! Parts of a line painted over: each glyph of a match is swapped for a bullet.
//! Positions and byte indices stay, so the cursor, selection, wrapping and
//! copying work on the real text.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::{Arc, RwLock};

use anyhow::Result;
use gpui::{
    Bounds, DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId, Hsla, LineLayout,
    MissingGlyphSink, Pixels, PlatformTextSystem, RenderGlyphParams, ShapedGlyph, Size,
    TextRenderingMode,
};

/// The byte ranges of a line to cover, sorted and not overlapping.
pub type FindCovered = fn(&str) -> Vec<Range<usize>>;

static COVER: RwLock<Option<FindCovered>> = RwLock::new(None);

/// A font with this OpenType feature is never covered. No font defines it.
pub const UNCOVERED_FEATURE: &str = "pfre";

/// Sets or clears what is covered. Lines already laid out keep their glyphs
/// until the caller drops the layout cache (`TextSystem::add_fonts`).
pub fn set_text_cover(find: Option<FindCovered>) {
    *COVER.write().unwrap_or_else(|error| error.into_inner()) = find;
}

/// A text system that covers what [`set_text_cover`] finds.
pub struct Covering {
    inner: Arc<dyn PlatformTextSystem>,
    uncovered: RwLock<HashSet<FontId>>,
}

impl Covering {
    /// Wraps the text system that shapes and rasterizes.
    pub fn new(inner: Arc<dyn PlatformTextSystem>) -> Self {
        Self {
            inner,
            uncovered: RwLock::default(),
        }
    }

    fn cover(&self, text: &str, fonts: &[FontRun], layout: &mut LineLayout) {
        let Some(find) = *COVER.read().unwrap_or_else(|error| error.into_inner()) else {
            return;
        };
        let uncovered = self
            .uncovered
            .read()
            .unwrap_or_else(|error| error.into_inner());
        // Not even searched: what a terminal prints would fill the memory.
        if fonts.iter().all(|run| uncovered.contains(&run.font_id)) {
            return;
        }
        let ranges = find(text);
        if ranges.is_empty() {
            return;
        }
        for run in &mut layout.runs {
            if uncovered.contains(&run.font_id) {
                continue;
            }
            // A font without a bullet shows nothing in the place of the text.
            let Some(mask) = ['\u{2022}', '*', ' ']
                .into_iter()
                .find_map(|mask| self.inner.glyph_for_char(run.font_id, mask))
            else {
                continue;
            };
            let glyphs = std::mem::take(&mut run.glyphs).into_iter().collect();
            run.glyphs = paint(glyphs, &ranges, mask).into_iter().collect();
        }
    }
}

fn paint(mut glyphs: Vec<ShapedGlyph>, ranges: &[Range<usize>], mask: GlyphId) -> Vec<ShapedGlyph> {
    for glyph in &mut glyphs {
        // A long line can hold thousands of ranges, so each glyph searches them.
        let next = ranges.partition_point(|range| range.end <= glyph.index);
        if ranges.get(next).is_some_and(|range| range.start <= glyph.index) {
            glyph.id = mask;
            glyph.is_emoji = false;
        }
    }
    glyphs
}

impl PlatformTextSystem for Covering {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.inner.add_fonts(fonts)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn MissingGlyphSink>>) {
        self.inner.set_missing_glyph_sink(sink)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.inner.all_font_names()
    }

    fn font_id(&self, descriptor: &Font) -> Result<FontId> {
        let id = self.inner.font_id(descriptor)?;
        let features = descriptor.features.tag_value_list();
        if features.iter().any(|(tag, _)| tag == UNCOVERED_FEATURE) {
            self.uncovered
                .write()
                .unwrap_or_else(|error| error.into_inner())
                .insert(id);
        }
        Ok(id)
    }

    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        self.inner.prewarm_fonts(font_ids)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(font_id)
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        self.inner.typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.inner.advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.inner.glyph_raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.inner.rasterize_glyph(params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let mut layout = self.inner.layout_line(text, font_size, runs);
        self.cover(text, runs, &mut layout);
        layout
    }

    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }

    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        self.inner.glyph_dilation_for_color(color)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_line_in_uncovered_fonts_alone_is_not_searched() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        set_text_cover(Some(|_| {
            ASKED.fetch_add(1, Ordering::Relaxed);
            Vec::new()
        }));
        let system = Covering::new(Arc::new(gpui::NoopTextSystem::new()));
        let mut font = gpui::font("Any");
        let line = |id| {
            let runs = [FontRun { len: 4, font_id: id }];
            system.layout_line("text", gpui::px(14.), &runs);
            ASKED.load(Ordering::Relaxed)
        };
        let id = system.font_id(&font).unwrap();
        assert_eq!(line(id), 1);
        font.features = gpui::FontFeatures(Arc::new(vec![(UNCOVERED_FEATURE.into(), 1)]));
        assert_eq!(line(system.font_id(&font).unwrap()), 1);
        set_text_cover(None);
    }

    #[test]
    fn a_long_line_full_of_matches_is_painted_quickly() {
        let glyphs: Vec<ShapedGlyph> = (0..200_000)
            .map(|index| ShapedGlyph {
                id: GlyphId(1),
                position: Default::default(),
                index,
                is_emoji: false,
            })
            .collect();
        let ranges: Vec<_> = (0..20_000).map(|n| n * 10 + 2..n * 10 + 5).collect();
        let started = Instant::now();
        let painted = paint(glyphs, &ranges, GlyphId(9));
        assert!(started.elapsed() < Duration::from_secs(1));
        let ids: Vec<u32> = painted[..11].iter().map(|glyph| glyph.id.0).collect();
        assert_eq!(ids, [1, 1, 9, 9, 9, 1, 1, 1, 1, 1, 1]);
        assert_eq!(painted.iter().filter(|g| g.id == GlyphId(9)).count(), 60_000);
    }
}

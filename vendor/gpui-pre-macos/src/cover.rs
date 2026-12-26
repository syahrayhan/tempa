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
    MissingGlyphSink, Pixels, PlatformTextSystem, RenderGlyphParams, Size, TextRenderingMode,
};

/// The byte ranges of a line to cover.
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

    fn cover(&self, text: &str, layout: &mut LineLayout) {
        let find = *COVER.read().unwrap_or_else(|error| error.into_inner());
        let Some(ranges) = find.map(|find| find(text)).filter(|found| !found.is_empty()) else {
            return;
        };
        let uncovered = self
            .uncovered
            .read()
            .unwrap_or_else(|error| error.into_inner());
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
            run.glyphs = std::mem::take(&mut run.glyphs)
                .into_iter()
                .map(|mut glyph| {
                    if ranges.iter().any(|range| range.contains(&glyph.index)) {
                        glyph.id = mask;
                        glyph.is_emoji = false;
                    }
                    glyph
                })
                .collect();
        }
    }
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
        self.cover(text, &mut layout);
        layout
    }

    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }

    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        self.inner.glyph_dilation_for_color(color)
    }
}

//! The icon of a captured app, kept with the source as T3 Code keeps it: 64
//! pixels, as a PNG data URL of at most 100 000 characters.

use std::io::Cursor;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::{Image, ImageFormat};

const PREFIX: &str = "data:image/png;base64,";
pub(super) const EDGE: u32 = 64;
const MAX_CHARS: usize = 100_000;

/// `picture` made into the data URL a source keeps.
pub(crate) fn data_url(picture: &[u8]) -> Option<String> {
    let small = image::load_from_memory(picture).ok()?.thumbnail(EDGE, EDGE);
    let mut png = Cursor::new(Vec::new());
    small.write_to(&mut png, image::ImageFormat::Png).ok()?;
    let url = format!("{PREFIX}{}", STANDARD.encode(png.into_inner()));
    (url.len() <= MAX_CHARS).then_some(url)
}

/// The icon to draw. A saved source is not trusted: only a PNG data URL within
/// the limits is one, and few bytes can say to be a huge picture.
pub(crate) fn image(url: &str) -> Option<Arc<Image>> {
    if url.len() > MAX_CHARS {
        return None;
    }
    let png = STANDARD.decode(url.strip_prefix(PREFIX)?).ok()?;
    // Its first chunk is always the header, with the width and the height.
    let side = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?));
    let small = side(16)? <= EDGE && side(20)? <= EDGE;
    (small && png.starts_with(b"\x89PNG") && png.get(12..16) == Some(b"IHDR"))
        .then(|| Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_is_made_small_and_only_a_png_data_url_is_drawn() {
        let mut large = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(512, 512)
            .write_to(&mut large, image::ImageFormat::Png)
            .unwrap();
        let url = data_url(&large.into_inner()).unwrap();
        let drawn = image(&url).unwrap();
        let small = image::load_from_memory(&drawn.bytes).unwrap();
        assert_eq!((small.width(), small.height()), (EDGE, EDGE));

        assert_eq!(data_url(b"not a picture"), None);
        assert!(image("https://example.com/icon.png").is_none());
        assert!(image("data:image/png;base64,PHN2Zz4=").is_none());
        assert!(image(&format!("{url}{}", "A".repeat(MAX_CHARS))).is_none());
        let mut wide = Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(EDGE + 1, 1)
            .write_to(&mut wide, image::ImageFormat::Png)
            .unwrap();
        let wide = format!("{PREFIX}{}", STANDARD.encode(wide.into_inner()));
        assert!(super::image(&wide).is_none());
    }
}

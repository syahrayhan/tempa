//! Local, typed previews for structured ACP output. The preview is only
//! bounded RGBA pixels, never a compressed input, remote URL or filesystem path.
use crate::{Item, ItemId, ItemKind, ItemStatus, ProviderSessionId, RunId, ThreadId};
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

pub const DETAIL_KEY: &str = "assistant_image";
pub const PREVIEW_EDGE: u32 = 512;

#[derive(Clone, PartialEq, Eq)]
pub struct PreviewPixels {
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

// Don't emit image bytes through event logs or debug snapshots.
impl fmt::Debug for PreviewPixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewPixels")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

impl PreviewPixels {
    pub fn dimensions(&self) -> Dimensions {
        Dimensions {
            width: self.width,
            height: self.height,
        }
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

/// How many pictures of one tool call are kept, and how large each may be.
pub const TOOL_IMAGES: usize = 4;
pub const TOOL_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// The key of `Item::detail` that says how many pictures a tool call returned.
pub const TOOL_IMAGES_KEY: &str = "images";

/// A picture a tool call returned, as the agent sent it: the bytes of its
/// result, never a path or a URL it named.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolImage {
    pub mime: String,
    pub bytes: Arc<[u8]>,
}

impl fmt::Debug for ToolImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolImage")
            .field("mime", &self.mime)
            .field("len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dimensions {
    pub width: u32,
    pub height: u32,
}

impl Dimensions {
    pub fn byte_len(self) -> Option<usize> {
        (self.width > 0
            && self.width <= PREVIEW_EDGE
            && self.height > 0
            && self.height <= PREVIEW_EDGE)
            .then(|| (self.width * self.height * 4) as usize)
    }
}

/// A local-only marker, including an inert copy whose ownership no longer
/// matches. Such rows aren't portable assistant text.
pub fn is_preview_item(item: &Item) -> bool {
    item.kind == ItemKind::AssistantMessage
        && item.text.is_empty()
        && item
            .detail
            .as_ref()
            .and_then(|detail| detail.get(DETAIL_KEY))
            .is_some()
}

/// The original assistant item owns the preview, not any row copied from it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedAssistantImage {
    pub item_id: ItemId,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub session_id: ProviderSessionId,
    pub dimensions: Option<Dimensions>,
}

impl OwnedAssistantImage {
    pub fn for_item(item: &Item, dimensions: Option<Dimensions>) -> Option<Self> {
        if item.kind != ItemKind::AssistantMessage
            || item.status != ItemStatus::Completed
            || !item.text.is_empty()
        {
            return None;
        }
        if let Some(size) = dimensions {
            size.byte_len()?;
        }
        Some(Self {
            item_id: item.id.clone(),
            thread_id: item.thread_id.clone(),
            run_id: item.run_id.clone()?,
            session_id: item.session_id.clone()?,
            dimensions,
        })
    }

    pub fn from_item(item: &Item, open_thread: &ThreadId) -> Option<Self> {
        if &item.thread_id != open_thread {
            return None;
        }
        let details = item.detail.as_ref()?.get(DETAIL_KEY)?;
        let saved = Self::deserialize(details).ok()?;
        (Self::for_item(item, saved.dimensions).as_ref() == Some(&saved)).then_some(saved)
    }
}

#[cfg(feature = "image-normalization")]
pub use normalization::{normalize_image, tool_image};

#[cfg(feature = "image-normalization")]
mod normalization {
    use super::*;
    use base64::Engine as _;
    use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader, Limits};
    use std::io::Cursor;
    use std::sync::Mutex;

    const MAX_INPUT: usize = 768 * 1024;
    const MAX_ENCODED: usize = MAX_INPUT.div_ceil(3) * 4;
    const MAX_SIDE: u32 = 2048;
    const MAX_PIXELS: u64 = 3_000_000;
    static DECODE: Mutex<()> = Mutex::new(());

    /// The picture in the base64 bytes of a tool result, typed by what the
    /// bytes are and not by what the agent called them.
    pub fn tool_image(encoded: &str) -> Option<ToolImage> {
        if encoded.len() > TOOL_IMAGE_BYTES.div_ceil(3) * 4 {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?;
        if bytes.len() > TOOL_IMAGE_BYTES {
            return None;
        }
        let mime = match image::guess_format(&bytes).ok()? {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::WebP => "image/webp",
            ImageFormat::Gif => "image/gif",
            _ => return None,
        };
        Some(ToolImage {
            mime: mime.to_owned(),
            bytes: bytes.into(),
        })
    }

    /// Accept only base64 bytes (not a data URI), in their declared raster
    /// format. Retain scaled color samples only, excluding all metadata.
    pub fn normalize_image(mime: &str, encoded: &str) -> Option<PreviewPixels> {
        if encoded.is_empty() || encoded.len() > MAX_ENCODED {
            return None;
        }
        let format = match mime {
            "image/png" => ImageFormat::Png,
            "image/jpeg" => ImageFormat::Jpeg,
            _ => return None,
        };
        let _decode = DECODE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?;
        if bytes.len() > MAX_INPUT || image::guess_format(&bytes).ok() != Some(format) {
            return None;
        }
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(20 * 1024 * 1024);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().ok()?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
            return None;
        }
        let orientation = decoder.orientation().ok()?;
        let mut decoded = DynamicImage::from_decoder(decoder).ok()?;
        decoded.apply_orientation(orientation);
        let mut scaled = if decoded.width().max(decoded.height()) > PREVIEW_EDGE {
            decoded.thumbnail(PREVIEW_EDGE, PREVIEW_EDGE).into_rgba8()
        } else {
            decoded.into_rgba8()
        };
        let (width, height) = scaled.dimensions();
        for pixel in scaled.pixels_mut().filter(|pixel| pixel.0[3] == 0) {
            pixel.0 = [0; 4]; // invisible RGB is not part of the preview
        }
        let dimensions = Dimensions { width, height };
        let rgba: Arc<[u8]> = scaled.into_raw().into();
        (rgba.len() == dimensions.byte_len()?).then_some(PreviewPixels {
            width,
            height,
            rgba,
        })
    }
}

#[cfg(all(test, feature = "image-normalization"))]
mod tests {
    use super::*;
    use base64::Engine as _;
    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use std::io::Cursor;

    #[test]
    fn normalization_limits_decode_and_keeps_only_visible_pixels() {
        let to_png = |img| {
            let mut buffer = Cursor::new(Vec::new());
            DynamicImage::ImageRgba8(img)
                .write_to(&mut buffer, ImageFormat::Png)
                .unwrap();
            base64::engine::general_purpose::STANDARD.encode(buffer.into_inner())
        };
        let input = to_png(RgbaImage::from_pixel(840, 420, Rgba([50, 100, 150, 255])));
        let preview = normalize_image("image/png", &input).unwrap();
        assert_eq!(
            preview.dimensions(),
            Dimensions {
                width: 512,
                height: 256
            }
        );
        assert_eq!(&preview.rgba()[..4], &[50, 100, 150, 255]);
        assert_eq!(preview.rgba().len(), 512 * 256 * 4);
        assert!(normalize_image("image/jpeg", &input).is_none());
        assert!(normalize_image("image/png", "not base64").is_none());
        assert!(normalize_image("image/png", &input[..28]).is_none());
        assert!(normalize_image("image/png", &to_png(RgbaImage::new(4096, 1))).is_none());
        let invisible = to_png(RgbaImage::from_pixel(2, 2, Rgba([50, 100, 150, 0])));
        assert!(
            normalize_image("image/png", &invisible)
                .unwrap()
                .rgba()
                .iter()
                .all(|&b| b == 0)
        );
    }
}

//! Bounded local preview loading. Never feed a URI to the image widget, open
//! executable formats, or treat an extension as proof of valid image content.
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read as _};
use std::path::Path;
use std::sync::{Arc, Mutex};

use gpui_kit::RenderImage;
use image::{DynamicImage, Frame, ImageDecoder as _, ImageFormat, ImageReader, Limits};

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SIDE: u32 = 8_192;
const MAX_PIXELS: u64 = 24_000_000;
pub(crate) const THUMB_EDGE: u32 = 192;
pub(crate) const VIEW_EDGE: u32 = 2_048;
// Limit transient decode memory even when several chats or windows switch.
static DECODE: Mutex<()> = Mutex::new(());

#[derive(Clone)]
pub(crate) struct Picture {
    pub(crate) frame: Arc<RenderImage>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

pub(crate) fn image_format(path: &Path) -> Option<ImageFormat> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "webp" => Some(ImageFormat::WebP),
        "gif" => Some(ImageFormat::Gif),
        "bmp" => Some(ImageFormat::Bmp),
        _ => None,
    }
}

pub(crate) type PreviewResult<T> = Result<T, &'static str>;

pub(crate) fn file_size(path: &Path) -> PreviewResult<u64> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| "This file no longer exists or isn't accessible.")?;
    if !meta.is_file() {
        return Err("Preview is only available for regular local files.");
    }
    Ok(meta.len())
}

fn local_file(path: &Path) -> PreviewResult<File> {
    // Also inspect the opened file. When supported, don't follow a replacement
    // symlink or block indefinitely if a file was replaced with a named pipe.
    file_size(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let file = options
        .open(path)
        .map_err(|_| "Couldn't open this local file.")?;
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Err("Preview is only available for regular local files.");
    }
    Ok(file)
}

pub(crate) fn read_picture(path: &Path, edge: u32) -> PreviewResult<Picture> {
    let format = image_format(path).ok_or("This image format can't be previewed.")?;
    let _permit = DECODE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = local_file(path)?;
    if file.metadata().is_ok_and(|m| m.len() > MAX_BYTES) {
        return Err("Image is too large to preview (limit: 16 MB).");
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Couldn't read this local image.")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Image is too large to preview (limit: 16 MB).");
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| "Image is unreadable or exceeds the preview limits.")?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err("Image dimensions are too large to preview.");
    }
    let orientation = decoder
        .orientation()
        .map_err(|_| "Couldn't read this image.")?;
    let mut decoded =
        DynamicImage::from_decoder(decoder).map_err(|_| "Couldn't decode this image.")?;
    decoded.apply_orientation(orientation);
    let (width, height) = (decoded.width(), decoded.height());
    // Show the first frame only. Neither the thumbnail nor the viewer keeps
    // original encoded bytes or accumulates frames from an animation.
    let mut pixels = if width.max(height) > edge {
        decoded.thumbnail(edge, edge).into_rgba8()
    } else {
        decoded.into_rgba8()
    };
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Picture {
        frame: Arc::new(RenderImage::new([Frame::new(pixels)])),
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_decode_preserves_aspect_and_rejects_invalid_inputs() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("fixture.PNG");
        image::RgbImage::from_pixel(320, 160, image::Rgb([20, 40, 60]))
            .save(&path)
            .unwrap();
        let picture = read_picture(&path, 80).unwrap();
        assert_eq!((picture.width, picture.height), (320, 160));
        let size = picture.frame.size(0);
        assert_eq!(size.width, 80.into());
        assert_eq!(size.height, 40.into());
        assert_eq!(&picture.frame.as_bytes(0).unwrap()[..4], &[60, 40, 20, 255]);
        image::RgbImage::new(MAX_SIDE + 1, 1).save(&path).unwrap();
        assert!(read_picture(&path, 80).is_err());
        fs::write(&path, "not a png").unwrap();
        assert!(read_picture(&path, 80).is_err());
        File::create(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(
            read_picture(&path, 80).err(),
            Some("Image is too large to preview (limit: 16 MB).")
        );
        fs::remove_file(&path).unwrap();
        assert!(read_picture(&path, 80).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_attachment_does_not_read_the_target() {
        let data = tempfile::tempdir().unwrap();
        let target = data.path().join("target.png");
        fs::write(&target, "untouched").unwrap();
        let path = data.path().join("link.png");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(
            read_picture(&path, THUMB_EDGE).err(),
            Some("Preview is only available for regular local files.")
        );
    }
}

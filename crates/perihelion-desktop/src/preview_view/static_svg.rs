//! Reads an SVG file as a still picture.
use std::{io::Read, sync::Arc};

use gpui_kit::{Image, ImageFormat};

const SVG_BYTES: u64 = 256 * 1024;
const MAX_EDGE: u16 = 1_600;

pub(super) fn load(file: impl Read) -> Result<(Arc<Image>, (u32, u32)), String> {
    let mut bytes = Vec::new();
    file.take(SVG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > SVG_BYTES {
        return Err("SVG exceeds the 256 KiB preview limit.".into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "SVG preview requires UTF-8 text.")?;
    let (png, dims) = perihelion_engine::svg_to_png(text, MAX_EDGE, false)?;
    Ok((Arc::new(Image::from_bytes(ImageFormat::Png, png)), dims))
}

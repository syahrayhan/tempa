//! Bounded local preview loading. Never feed a URI to the image widget, open
//! executable formats, or treat an extension as proof of valid image content.
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read as _};
use std::path::Path;
use std::sync::{Arc, Mutex};

use gpui_kit::RenderImage;
use image::codecs::webp::WebPDecoder;
use image::{DynamicImage, Frame, ImageDecoder as _, ImageFormat, ImageReader, Limits};

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SIDE: u32 = 8_192;
const MAX_PIXELS: u64 = 24_000_000;
pub(crate) const THUMB_EDGE: u32 = 192;
pub(crate) const VIEW_EDGE: u32 = 2_048;
/// Twice the width of a captured picture's card.
pub(crate) const CARD_EDGE: u32 = 416;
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
    read_open_picture(local_file(path)?, format, edge)
}

/// Whether `bytes` decode to a picture small enough to draw behind a chat.
pub(crate) fn check_background(bytes: &[u8]) -> PreviewResult<()> {
    let _permit = DECODE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let format = image::guess_format(bytes).map_err(|_| BAD_BACKGROUND)?;
    if is_animated(Cursor::new(bytes)) {
        return Err("A background can't be animated. The background is unchanged.");
    }
    decode(bytes.to_vec(), format)
        .map(drop)
        .map_err(|_| BAD_BACKGROUND)
}

/// Whether this is an animated WebP, of which GPUI decodes every frame without
/// a limit. Reads only the chunk headers.
fn is_animated(source: impl std::io::BufRead + std::io::Seek) -> bool {
    WebPDecoder::new(source).is_ok_and(|decoder| decoder.has_animation())
}

pub(crate) fn is_animated_file(path: &Path) -> bool {
    local_file(path).is_ok_and(|file| is_animated(std::io::BufReader::new(file)))
}

const BAD_BACKGROUND: &str = "That image is damaged, or larger than 8192 pixels on a side \
                              or 24 megapixels. The background is unchanged.";

/// Decodes `bytes` within the preview limits, upright.
pub(crate) fn decode(bytes: Vec<u8>, format: ImageFormat) -> PreviewResult<DynamicImage> {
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
    Ok(decoded)
}

fn read_open_picture(file: File, format: ImageFormat, edge: u32) -> PreviewResult<Picture> {
    let _permit = DECODE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    scaled_picture(read_bytes(file)?, format, edge)
}

fn read_bytes(file: File) -> PreviewResult<Vec<u8>> {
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
    Ok(bytes)
}

/// The bytes of a picture file as they are, within the preview limits.
pub(crate) fn picture_bytes(path: &Path) -> PreviewResult<Vec<u8>> {
    read_bytes(local_file(path)?)
}

/// [`read_picture`] for bytes already in hand, within the same limits.
pub(crate) fn picture_of(bytes: Vec<u8>, format: ImageFormat, edge: u32) -> PreviewResult<Picture> {
    let _permit = DECODE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    scaled_picture(bytes, format, edge)
}

fn scaled_picture(bytes: Vec<u8>, format: ImageFormat, edge: u32) -> PreviewResult<Picture> {
    let decoded = decode(bytes, format)?;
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

/// Paths recorded by actual attachment controls, never inferred from prompt
/// text, provider responses, or a persisted absolute pathname.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickedAttachment {
    checkout: std::path::PathBuf,
    source: perihelion_core::AttachmentRoot,
    relative: String,
    /// The window a SnapShot pictured.
    pub(crate) snap: Option<Arc<perihelion_engine::snapshots::SnapShotSource>>,
}

pub(crate) fn pasted_root() -> std::path::PathBuf {
    std::env::temp_dir().join("perihelion-pasted")
}

fn relative_path(path: &str) -> Option<&Path> {
    let relative = Path::new(path);
    (path.len() <= 1024
        && !relative.has_root()
        && path.split('/').count() <= 24
        && path.split('/').all(|part| !matches!(part, "" | "." | "..")))
    .then_some(relative)
}

impl PickedAttachment {
    pub(crate) fn local(path: &Path, checkout: &Path) -> Option<Self> {
        Self::from_path(
            path,
            checkout,
            checkout,
            perihelion_core::AttachmentRoot::Checkout,
        )
    }

    pub(crate) fn pasted(path: &Path, checkout: &Path) -> Option<Self> {
        Self::from_path(
            path,
            checkout,
            &pasted_root(),
            perihelion_core::AttachmentRoot::Pasted,
        )
    }

    fn from_path(
        path: &Path,
        checkout: &Path,
        root: &Path,
        source: perihelion_core::AttachmentRoot,
    ) -> Option<Self> {
        let relative = path.strip_prefix(root).ok()?.to_str()?;
        relative_path(relative)?;
        Some(Self {
            checkout: checkout.to_owned(),
            source,
            relative: relative.to_owned(),
            snap: None,
        })
    }
}

pub(crate) enum SentPreview {
    Picture(Picture),
    #[cfg(unix)]
    Rich(Box<crate::preview_view::AttachmentContent>),
    File {
        bytes: u64,
    },
}

pub(crate) use sent_local::{
    bytes as read_sent_bytes, copy as copy_sent_video, record as record_attachment,
    view as read_sent_preview,
};

/// A private copy of a file, for a player that takes a path. It is removed when
/// dropped, unless a draft was given it.
pub(crate) struct PrivateCopy {
    pub(crate) path: std::path::PathBuf,
    pub(crate) keep: std::sync::atomic::AtomicBool,
}

impl Drop for PrivateCopy {
    fn drop(&mut self) {
        if !*self.keep.get_mut() {
            let _ = fs::remove_file(&self.path);
            let _ = self.path.parent().map(fs::remove_dir);
        }
    }
}

#[cfg(unix)]
mod sent_local {
    use super::*;
    use perihelion_core::{AttachmentRoot, AttachmentVersion, SentAttachmentLocator};
    use rustix::fs::{self as posix, AtFlags, FileType, Mode, OFlags, Stat};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Component;

    const MISSING: &str = "The original attachment is no longer available in this chat.";
    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);

    fn directory(path: &Path) -> Option<File> {
        let fd = posix::open(path, DIRECTORY, Mode::empty()).ok()?;
        Some(fd.into())
    }

    fn directory_id(dir: &File) -> Option<(u64, u64)> {
        let data = dir.metadata().ok()?;
        Some((data.dev(), data.ino()))
    }

    fn regular_entry(
        root: File,
        relative: &Path,
    ) -> Option<(File, &std::ffi::OsStr, AttachmentVersion)> {
        let mut dir = root;
        let mut parts = relative.components().peekable();
        let device = dir.metadata().ok()?.dev();
        while let Some(Component::Normal(name)) = parts.next() {
            if parts.peek().is_none() {
                let st = posix::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
                let file_version = version(st)?;
                return (file_version.device == device).then_some((dir, name, file_version));
            }
            dir = posix::openat(&dir, name, DIRECTORY, Mode::empty())
                .ok()?
                .into();
            if dir.metadata().ok()?.dev() != device {
                return None;
            }
        }
        None
    }

    // The raw integer widths differ between Unix targets.
    #[allow(clippy::unnecessary_cast)]
    fn version(st: Stat) -> Option<AttachmentVersion> {
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_nlink != 1 {
            return None;
        }
        Some(AttachmentVersion {
            device: st.st_dev as u64,
            inode: st.st_ino as u64,
            bytes: u64::try_from(st.st_size).ok()?,
            modified: (st.st_mtime as i64, st.st_mtime_nsec as i64),
            changed: (st.st_ctime as i64, st.st_ctime_nsec as i64),
        })
    }

    fn location(root: AttachmentRoot, checkout: File) -> Option<File> {
        match root {
            AttachmentRoot::Checkout => Some(checkout),
            AttachmentRoot::Pasted => directory(&pasted_root()),
        }
    }

    pub(crate) fn record(
        input: &PickedAttachment,
        workdir: &Path,
    ) -> Option<SentAttachmentLocator> {
        if input.checkout != workdir {
            return None;
        }
        let checkout = directory(workdir)?;
        let checkout_id = directory_id(&checkout)?;
        let source = location(input.source, checkout)?;
        let directory_id = directory_id(&source)?;
        let (_, _, original) = regular_entry(source, relative_path(&input.relative)?)?;
        Some(SentAttachmentLocator {
            root: input.source,
            relative_path: input.relative.clone(),
            checkout_id,
            directory_id,
            original,
        })
    }

    /// The directory and name of the file `locator` means, if it still is the
    /// same regular file.
    fn entry<'a>(
        locator: &'a SentAttachmentLocator,
        workdir: &Path,
    ) -> PreviewResult<(File, &'a std::ffi::OsStr, &'a Path, AttachmentVersion)> {
        // Anchor walks to the same opened directories. Never follow child
        // symlinks or reopen a pathname after validating its identity.
        let checkout = directory(workdir).ok_or(MISSING)?;
        if directory_id(&checkout) != Some(locator.checkout_id) {
            return Err(MISSING);
        }
        let root = location(locator.root, checkout).ok_or(MISSING)?;
        if directory_id(&root) != Some(locator.directory_id) {
            return Err(MISSING);
        }
        let relative = relative_path(&locator.relative_path).ok_or(MISSING)?;
        let (parent, name, current) = regular_entry(root, relative).ok_or(MISSING)?;
        if current != locator.original {
            return Err(MISSING);
        }
        Ok((parent, name, relative, current))
    }

    fn unchanged(file: &impl std::os::fd::AsFd, original: &AttachmentVersion) -> bool {
        posix::fstat(file).ok().and_then(version).as_ref() == Some(original)
    }

    fn open(
        parent: &File,
        name: &std::ffi::OsStr,
        original: &AttachmentVersion,
    ) -> PreviewResult<File> {
        let fd = posix::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| MISSING)?;
        if !unchanged(&fd, original) {
            return Err(MISSING);
        }
        Ok(fd.into())
    }

    /// A sent video, copied from the file the locator still means.
    pub(crate) fn copy(
        locator: &SentAttachmentLocator,
        workdir: &Path,
    ) -> PreviewResult<PrivateCopy> {
        const MAX_VIDEO_BYTES: u64 = 512 * 1024 * 1024;
        const FAILED: &str = "Couldn't keep a private copy of this video.";
        let (parent, name, relative, current) = entry(locator, workdir)?;
        if current.bytes > MAX_VIDEO_BYTES {
            return Err("Video is too large to play (limit: 512 MB).");
        }
        let kept = relative
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(MISSING)?;
        let file = open(&parent, name, &locator.original)?;
        let (path, mut out) = crate::snapshot::private_file(kept).map_err(|_| FAILED)?;
        let copy = PrivateCopy {
            path,
            keep: Default::default(),
        };
        std::io::copy(&mut (&file).take(current.bytes), &mut out).map_err(|_| FAILED)?;
        if !unchanged(&file, &locator.original) {
            return Err(MISSING);
        }
        Ok(copy)
    }

    /// A sent picture's file as it is.
    pub(crate) fn bytes(locator: &SentAttachmentLocator, workdir: &Path) -> PreviewResult<Vec<u8>> {
        let (parent, name, relative, _) = entry(locator, workdir)?;
        image_format(relative).ok_or(MISSING)?;
        let file = open(&parent, name, &locator.original)?;
        let bytes = read_bytes(file.try_clone().map_err(|_| MISSING)?)?;
        if !unchanged(&file, &locator.original) {
            return Err(MISSING);
        }
        Ok(bytes)
    }

    pub(crate) fn view(
        locator: &SentAttachmentLocator,
        workdir: &Path,
    ) -> PreviewResult<SentPreview> {
        let (parent, name, relative, current) = entry(locator, workdir)?;
        let format = image_format(relative);
        let kind = crate::preview_view::attachment_kind(relative);
        if format.is_none() && kind.is_none() {
            // No approved file-descriptor renderer for this format.
            return Ok(SentPreview::File {
                bytes: current.bytes,
            });
        }
        // Drop the decoded result if an in-place edit raced the read.
        let file = open(&parent, name, &locator.original)?;
        let input = file.try_clone().map_err(|_| MISSING)?;
        let result = match (format, kind) {
            (Some(format), _) => {
                read_open_picture(input, format, VIEW_EDGE).map(SentPreview::Picture)
            }
            (None, Some(kind)) => Ok(SentPreview::Rich(Box::new(
                crate::preview_view::load_attachment(input, relative, kind, current.bytes),
            ))),
            _ => unreachable!("only kinds with a verified decoder reach this branch"),
        };
        if !unchanged(&file, &locator.original) {
            return Err(MISSING);
        }
        result
    }
}

#[cfg(not(unix))]
mod sent_local {
    use super::*;
    use perihelion_core::SentAttachmentLocator;

    pub(crate) fn record(_: &PickedAttachment, _: &Path) -> Option<SentAttachmentLocator> {
        None
    }

    pub(crate) fn bytes(_: &SentAttachmentLocator, _: &Path) -> PreviewResult<Vec<u8>> {
        Err("The original attachment is no longer available in this chat.")
    }

    pub(crate) fn copy(_: &SentAttachmentLocator, _: &Path) -> PreviewResult<PrivateCopy> {
        Err("The original attachment is no longer available in this chat.")
    }

    pub(crate) fn view(_: &SentAttachmentLocator, _: &Path) -> PreviewResult<SentPreview> {
        Err("The original attachment is no longer available in this chat.")
    }
}

/// A two-frame 2x2 WebP, which the `image` crate can't write.
#[cfg(test)]
pub(crate) fn animated_webp() -> Vec<u8> {
    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let size = (data.len() as u32).to_le_bytes();
        let mut chunk = [&name[..], &size, data].concat();
        chunk.resize(chunk.len() + data.len() % 2, 0);
        chunk
    }
    let mut still = Cursor::new(Vec::new());
    image::RgbaImage::new(2, 2)
        .write_to(&mut still, ImageFormat::WebP)
        .unwrap();
    // The `VP8L` chunk follows the 12-byte file header.
    let picture = &still.get_ref()[12..];
    // Offset 0,0, size 2x2 (stored less one), 100 ms.
    let frame = [&[0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 100, 0, 0, 0], picture].concat();
    let body = [
        b"WEBP".to_vec(),
        // Animation and alpha flags, then the canvas size less one.
        chunk(b"VP8X", &[0x12, 0, 0, 0, 1, 0, 0, 1, 0, 0]),
        chunk(b"ANIM", &[0; 6]),
        chunk(b"ANMF", &frame),
        chunk(b"ANMF", &frame),
    ]
    .concat();
    chunk(b"RIFF", &body)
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
    fn sent_preview_checks_original_file_and_both_checkout_boundaries() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let a = root.join("first");
        let b = root.join("other");
        let outside = root.join("outside");
        for path in [&a, &b, &outside] {
            fs::create_dir(path).unwrap();
            fs::create_dir(path.join("nested")).unwrap();
            image::RgbImage::from_pixel(24, 12, image::Rgb([15, 25, 35]))
                .save(path.join("nested/photo.png"))
                .unwrap();
        }
        let photo = a.join("nested/photo.png");
        let original = PickedAttachment::local(&photo, &a).unwrap();
        let recorded = record_attachment(&original, &a).unwrap();
        assert!(
            matches!(read_sent_preview(&recorded, &a), Ok(SentPreview::Picture(p))
            if (p.width, p.height) == (24, 12))
        );
        assert!(read_sent_preview(&recorded, &b).is_err());
        assert!(record_attachment(&original, &b).is_none());
        assert!(PickedAttachment::local(&outside.join("nested/photo.png"), &a).is_none());

        // Rich text can only be opened for the exact recorded version. Changing it in place
        // doesn't show a different version under the old message.
        let notes = a.join("notes.txt");
        fs::write(&notes, "Notes").unwrap();
        let notes_recorded =
            record_attachment(&PickedAttachment::local(&notes, &a).unwrap(), &a).unwrap();
        assert!(matches!(
            read_sent_preview(&notes_recorded, &a),
            Ok(SentPreview::Rich(_))
        ));
        fs::write(&notes, "Revised notes").unwrap();
        assert!(read_sent_preview(&notes_recorded, &a).is_err());

        // Local links never qualify, including a linked parent directory.
        let linked = a.join("shortcut.png");
        std::os::unix::fs::symlink(outside.join("nested/photo.png"), &linked).unwrap();
        assert!(record_attachment(&PickedAttachment::local(&linked, &a).unwrap(), &a).is_none());
        let linked_dir = a.join("shortcut");
        std::os::unix::fs::symlink(outside.join("nested"), &linked_dir).unwrap();
        assert!(
            record_attachment(
                &PickedAttachment::local(&linked_dir.join("photo.png"), &a).unwrap(),
                &a,
            )
            .is_none()
        );
        let hardlink = a.join("duplicate.png");
        fs::hard_link(outside.join("nested/photo.png"), &hardlink).unwrap();
        assert!(record_attachment(&PickedAttachment::local(&hardlink, &a).unwrap(), &a).is_none());
        fs::remove_file(photo).unwrap();
        assert!(read_sent_preview(&recorded, &a).is_err());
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

    #[test]
    fn a_background_must_decode_within_the_limits() {
        let png = |width, height| {
            let mut bytes = Cursor::new(Vec::new());
            image::RgbImage::new(width, height)
                .write_to(&mut bytes, ImageFormat::Png)
                .unwrap();
            bytes.into_inner()
        };
        assert!(check_background(&png(24, 12)).is_ok());
        assert!(check_background(b"\x89PNG\r\n\x1a\nrest").is_err());
        let good = png(24, 12);
        assert!(check_background(&good[..good.len() / 2]).is_err());
        assert!(check_background(&png(MAX_SIDE + 1, 1)).is_err());
    }

    #[test]
    fn an_animated_webp_is_no_background() {
        use image::AnimationDecoder as _;
        let bytes = animated_webp();
        // It is a sound animation, as GPUI would decode it.
        let frames = WebPDecoder::new(Cursor::new(&bytes)).unwrap().into_frames();
        assert_eq!(frames.collect_frames().unwrap().len(), 2);
        assert!(check_background(&bytes).unwrap_err().contains("animated"));
        assert!(check_background(&still_webp()).is_ok());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moving.webp");
        std::fs::write(&path, bytes).unwrap();
        assert!(is_animated_file(&path));
        std::fs::write(&path, still_webp()).unwrap();
        assert!(!is_animated_file(&path));
    }

    fn still_webp() -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbaImage::new(2, 2)
            .write_to(&mut bytes, ImageFormat::WebP)
            .unwrap();
        bytes.into_inner()
    }
}

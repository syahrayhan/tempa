//! In-memory before/after review of the current worktree's native browser viewport.
//! No desktop capture, screenshot files, clipboard, or provider integration.

use std::{io::Cursor, sync::Arc};

use gpui_kit::RenderImage;
use url::Url;

mod native;
pub(super) use native::capture;

const MAX_PIXELS: u32 = 8_388_608;
const MAX_IMAGE_BYTES: usize = (MAX_PIXELS as usize) * 8 + 65_536;
const NO_IMAGE: &str = "The preview didn't return an image. Try capturing again.";
const BAD_IMAGE: &str = "The preview returned an invalid image.";
const TOO_LARGE: &str =
    "The viewport is too large to capture. Narrow the Browser pane and try again.";
const ROUTE_MISMATCH: &str = "Return to the exact Before page, or take a new Before.";
const SIZE_MISMATCH: &str = "Match the Before viewport size and zoom, or take a new Before.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shot {
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq)]
struct Viewport {
    width: f64,
    height: f64,
    scale: f64,
    zoom: f64,
    magnification: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct Source {
    route: Url,
    viewport: Viewport,
}

impl Source {
    fn compare(&self, other: &Self) -> Result<(), &'static str> {
        if self.route != other.route {
            Err(ROUTE_MISMATCH)
        } else if self.viewport != other.viewport {
            Err(SIZE_MISMATCH)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone)]
struct Snapshot {
    source: Source,
    pixels: (u32, u32),
    image: Arc<RenderImage>,
}

impl Snapshot {
    fn decode(source: Source, data: &[u8]) -> Result<Self, &'static str> {
        if data.is_empty() {
            return Err(NO_IMAGE);
        }
        if data.len() > MAX_IMAGE_BYTES {
            return Err(TOO_LARGE);
        }
        let mut reader =
            image::ImageReader::with_format(Cursor::new(data), image::ImageFormat::Tiff);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some((MAX_IMAGE_BYTES as u64) * 2);
        reader.limits(limits);
        let decoder = reader.into_decoder().map_err(|_| BAD_IMAGE)?;
        use image::ImageDecoder as _;
        let pixels = decoder.dimensions();
        if !valid_pixels(pixels) {
            return Err(TOO_LARGE);
        }
        let mut bitmap = image::DynamicImage::from_decoder(decoder)
            .map_err(|_| BAD_IMAGE)?
            .into_rgba8();
        // GPUI expects BGRA, which still permits a direct, exact pixel comparison.
        for pixel in bitmap.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
            bitmap
        )]));
        Ok(Self {
            source,
            pixels,
            image,
        })
    }

    fn changes_from(&self, before: &Self) -> Result<usize, &'static str> {
        self.source.compare(&before.source)?;
        if self.pixels != before.pixels {
            return Err(SIZE_MISMATCH);
        }
        Ok(self
            .image
            .as_bytes(0)
            .ok_or(BAD_IMAGE)?
            .as_chunks::<4>()
            .0
            .iter()
            .zip(
                before
                    .image
                    .as_bytes(0)
                    .ok_or(BAD_IMAGE)?
                    .as_chunks::<4>()
                    .0,
            )
            .filter(|(after, before)| after != before)
            .count())
    }
}

fn valid_pixels((width, height): (u32, u32)) -> bool {
    width > 0
        && height > 0
        && width <= 8192
        && height <= 8192
        && width.saturating_mul(height) <= MAX_PIXELS
}

#[derive(Default)]
pub(super) struct Review {
    last_request: u64,
    pending: Option<Request>,
    before: Option<Snapshot>,
    after: Option<(Snapshot, usize)>,
    pub(super) comparing: bool,
    notice: Option<&'static str>,
}

struct Request {
    id: u64,
    shot: Shot,
    source: Source,
}

struct Finished {
    snapshot: Snapshot,
    changed: Option<usize>,
}

impl Review {
    fn begin(&mut self, shot: Shot, source: Source) -> Result<u64, &'static str> {
        if shot == Shot::After {
            source.compare(&self.before.as_ref().ok_or("Capture Before first.")?.source)?;
        }
        self.last_request = self.last_request.wrapping_add(1);
        self.pending = Some(Request {
            id: self.last_request,
            shot,
            source,
        });
        self.notice = None;
        Ok(self.last_request)
    }

    fn finish(
        &mut self,
        id: u64,
        current: Result<Source, &'static str>,
        result: Result<Finished, &'static str>,
    ) {
        if self.pending.as_ref().map(|pending| pending.id) != Some(id) {
            return;
        }
        let Some(request) = self.pending.take() else {
            return;
        };
        let result = current
            .and_then(|current| request.source.compare(&current))
            .and(result);
        match result {
            Ok(Finished { snapshot, changed }) => match request.shot {
                Shot::Before => {
                    self.before = Some(snapshot);
                    self.after = None;
                }
                Shot::After => {
                    self.after = changed.map(|count| (snapshot, count));
                    self.comparing = self.after.is_some();
                }
            },
            Err(reason) => self.notice = Some(reason),
        }
    }

    pub(super) fn pause(&mut self) {
        self.pending = None;
        self.comparing = false;
    }

    pub(super) fn clear(&mut self) {
        self.pause();
        self.before = None;
        self.after = None;
        self.notice = None;
        // Keep the sequence: an older result must never match a new request.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &str) -> Source {
        Source {
            route: Url::parse(&format!("http://localhost:9876{path}")).unwrap(),
            viewport: Viewport {
                width: 200.,
                height: 300.,
                scale: 2.,
                zoom: 1.,
                magnification: 1.,
            },
        }
    }

    fn fixture(source: Source, bytes: &[u8; 8]) -> Snapshot {
        use image::ImageEncoder as _;
        let mut tiff = Cursor::new(Vec::new());
        image::codecs::tiff::TiffEncoder::new(&mut tiff)
            .write_image(bytes, 2, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        Snapshot::decode(source, &tiff.into_inner()).unwrap()
    }

    #[test]
    fn synthetic_snapshots_count_actual_changed_pixels() {
        let route = source("/one");
        let before = fixture(route.clone(), &[0, 40, 120, 255, 0, 40, 120, 255]);
        assert_eq!(before.changes_from(&before), Ok(0));
        let after = fixture(route, &[99, 80, 60, 255, 0, 40, 120, 255]);
        assert_eq!(after.changes_from(&before), Ok(1));
        assert_eq!(after.image.as_bytes(0).unwrap()[..4], [60, 80, 99, 255]);
    }

    #[test]
    fn mismatch_is_explained_before_capturing_after() {
        let page = source("/one?width=80#demo");
        let mut state = Review {
            before: Some(fixture(page.clone(), &[0; 8])),
            ..Review::default()
        };
        assert_eq!(
            state.begin(Shot::After, source("/two")),
            Err(ROUTE_MISMATCH)
        );
        assert_eq!(
            state.begin(Shot::After, source("/one?width=80#other")),
            Err(ROUTE_MISMATCH)
        );
        let mut resized = page.clone();
        resized.viewport.scale = 1.;
        assert_eq!(state.begin(Shot::After, resized), Err(SIZE_MISMATCH));
        assert!(state.pending.is_none());
        assert!(state.before.is_some());
        assert!(state.begin(Shot::After, page).is_ok());
    }

    #[test]
    fn late_capture_cannot_cross_clear_switch_or_reload() {
        let mut state = Review::default();
        let page = source("/one");
        let first = state.begin(Shot::Before, page.clone()).unwrap();
        state.clear();
        let second = state.begin(Shot::Before, page.clone()).unwrap();
        state.finish(first, Ok(page.clone()), Err(BAD_IMAGE));
        assert_eq!(state.pending.as_ref().unwrap().id, second);
        assert!(state.notice.is_none());

        state.pause(); // e.g. reload; new captures continue to work.
        state.finish(second, Ok(page.clone()), Err(NO_IMAGE));
        assert!(state.pending.is_none());
        assert!(state.notice.is_none());
        assert!(state.before.is_none());
        let third = state.begin(Shot::Before, page.clone()).unwrap();
        state.finish(
            third,
            Ok(source("/redirected")),
            Ok(Finished {
                snapshot: fixture(page, &[0; 8]),
                changed: None,
            }),
        );
        assert_eq!(state.notice, Some(ROUTE_MISMATCH));
        assert!(state.before.is_none());
    }

    #[test]
    fn missing_or_invalid_image_never_produces_a_snapshot() {
        let page = source("/one");
        assert!(matches!(Snapshot::decode(page.clone(), &[]), Err(NO_IMAGE)));
        assert!(matches!(
            Snapshot::decode(page, b"not a TIFF"),
            Err(BAD_IMAGE)
        ));
        assert!(!valid_pixels((8192, 8192)));
        assert!(!valid_pixels((1200, 0)));
    }
}

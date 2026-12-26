//! Writes page pictures to an H.264 MP4 with AVFoundation, on a thread of its own.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{Encode, Encoding, RefEncode, class, msg_send};
use objc2_foundation::{NSDictionary, NSError, NSRect, NSString, NSURL};

/// `CGImage`, only ever held by pointer.
#[repr(C)]
pub(crate) struct CgImageRef([u8; 0]);
// SAFETY: the encoding of `CGImageRef`.
unsafe impl RefEncode for CgImageRef {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
}

/// A retained `CGImage`.
pub(crate) struct Picture(NonNull<CgImageRef>);
// SAFETY: a CGImage never changes and its reference count is atomic.
unsafe impl Send for Picture {}

impl Picture {
    /// The bitmap of a snapshot, an `NSImage`.
    pub(crate) fn of(image: &AnyObject) -> Option<Self> {
        // SAFETY: `image` is an NSImage; nil arguments ask for its own size.
        let cg: *mut CgImageRef = unsafe {
            msg_send![
                image,
                CGImageForProposedRect: null_mut::<NSRect>(),
                context: null::<AnyObject>(),
                hints: null::<AnyObject>()
            ]
        };
        let cg = NonNull::new(cg)?;
        // SAFETY: the image is valid here, and released again on drop.
        unsafe { CGImageRetain(cg.as_ptr()) };
        Some(Self(cg))
    }

    fn size(&self) -> (usize, usize) {
        // SAFETY: a retained image.
        unsafe {
            (
                CGImageGetWidth(self.0.as_ptr()),
                CGImageGetHeight(self.0.as_ptr()),
            )
        }
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: retained in `of`.
        unsafe { CGImageRelease(self.0.as_ptr()) };
    }
}

/// A picture and when it was taken, from the start of the recording.
pub(crate) struct Frame {
    pub(crate) picture: Picture,
    pub(crate) at: Duration,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}
// SAFETY: CoreMedia's layout and encoding of `CMTime`.
unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING],
    );
}

fn time(at: Duration) -> CMTime {
    CMTime {
        value: i64::try_from(at.as_micros()).unwrap_or(i64::MAX),
        timescale: 1_000_000,
        // kCMTimeFlags_Valid
        flags: 1,
        epoch: 0,
    }
}

#[repr(C)]
struct CVBuffer([u8; 0]);
// SAFETY: the encoding of `CVPixelBufferRef`.
unsafe impl RefEncode for CVBuffer {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CVBuffer", &[]));
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVFileTypeMPEG4: &'static NSString;
    static AVMediaTypeVideo: &'static NSString;
    static AVVideoCodecKey: &'static NSString;
    static AVVideoCodecTypeH264: &'static NSString;
    static AVVideoWidthKey: &'static NSString;
    static AVVideoHeightKey: &'static NSString;
    static AVVideoCompressionPropertiesKey: &'static NSString;
    static AVVideoAverageBitRateKey: &'static NSString;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferCreate(
        allocator: *const c_void,
        width: usize,
        height: usize,
        format: u32,
        attributes: *const c_void,
        out: *mut *mut CVBuffer,
    ) -> i32;
    fn CVPixelBufferLockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buffer: *mut CVBuffer) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRow(buffer: *mut CVBuffer) -> usize;
    fn CVPixelBufferRelease(buffer: *mut CVBuffer);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageRetain(image: *mut CgImageRef) -> *mut CgImageRef;
    fn CGImageRelease(image: *mut CgImageRef);
    fn CGImageGetWidth(image: *mut CgImageRef) -> usize;
    fn CGImageGetHeight(image: *mut CgImageRef) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGContextRelease(context: *mut c_void);
    fn CGContextSetRGBFillColor(context: *mut c_void, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(context: *mut c_void, rect: NSRect);
    fn CGContextDrawImage(context: *mut c_void, rect: NSRect, image: *mut CgImageRef);
}

/// Premultiplied BGRA, which `kCVPixelFormatType_32BGRA` stores.
const BITMAP_INFO: u32 = 2 | (2 << 12);
const PIXEL_FORMAT: u32 = u32::from_be_bytes(*b"BGRA");
const FAILED: &str = "The recording could not be written.";

fn number(value: usize) -> Retained<AnyObject> {
    // SAFETY: NSNumber's constructor.
    unsafe { msg_send![class!(NSNumber), numberWithUnsignedInteger: value] }
}

fn dictionary(entries: &[(&NSString, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = entries.iter().map(|(key, _)| *key).collect();
    let values: Vec<&AnyObject> = entries.iter().map(|(_, value)| *value).collect();
    NSDictionary::from_slices(&keys, &values)
}

struct Writer {
    writer: Retained<AnyObject>,
    input: Retained<AnyObject>,
    adaptor: Retained<AnyObject>,
    width: usize,
    height: usize,
}

/// Why `writer` failed, when AVFoundation says.
fn failure(writer: &AnyObject) -> String {
    // SAFETY: `error` is nil or the writer's NSError.
    let error: Option<Retained<NSError>> = unsafe { msg_send![writer, error] };
    match error {
        Some(error) => format!("{FAILED} {}", error.localizedDescription()),
        None => FAILED.into(),
    }
}

impl Writer {
    fn new(path: &Path, (width, height): (usize, usize), rate: u16) -> Result<Self, String> {
        // H.264 takes even sides.
        let (width, height) = ((width & !1).max(2), (height & !1).max(2));
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str().ok_or(FAILED)?));
        let bitrate = (width * height * usize::from(rate) / 20).clamp(2_500_000, 50_000_000);
        // SAFETY: AVFoundation's constants, classes and selectors, with the types they take.
        unsafe {
            let mut error: *mut NSError = null_mut();
            let writer: Option<Retained<AnyObject>> = msg_send![
                class!(AVAssetWriter),
                assetWriterWithURL: &*url,
                fileType: AVFileTypeMPEG4,
                error: &mut error
            ];
            let Some(writer) = writer else {
                return Err(match error.as_ref() {
                    Some(error) => format!("{FAILED} {}", error.localizedDescription()),
                    None => FAILED.into(),
                });
            };
            let compression = dictionary(&[(AVVideoAverageBitRateKey, &number(bitrate))]);
            let settings = dictionary(&[
                (AVVideoCodecKey, AVVideoCodecTypeH264),
                (AVVideoWidthKey, &number(width)),
                (AVVideoHeightKey, &number(height)),
                (AVVideoCompressionPropertiesKey, &compression),
            ]);
            let input: Retained<AnyObject> = msg_send![
                class!(AVAssetWriterInput),
                assetWriterInputWithMediaType: AVMediaTypeVideo,
                outputSettings: &*settings
            ];
            let _: () = msg_send![&*input, setExpectsMediaDataInRealTime: Bool::YES];
            let adaptor: Retained<AnyObject> = msg_send![
                class!(AVAssetWriterInputPixelBufferAdaptor),
                assetWriterInputPixelBufferAdaptorWithAssetWriterInput: &*input,
                sourcePixelBufferAttributes: null::<NSDictionary<NSString, AnyObject>>()
            ];
            let _: () = msg_send![&*writer, addInput: &*input];
            let started: bool = msg_send![&*writer, startWriting];
            if !started {
                return Err(failure(&writer));
            }
            let _: () = msg_send![&*writer, startSessionAtSourceTime: time(Duration::ZERO)];
            Ok(Self {
                writer,
                input,
                adaptor,
                width,
                height,
            })
        }
    }

    /// Draws `picture` inside the first one's size, on black where its shape differs.
    fn append(&self, picture: &Picture, at: Duration) -> bool {
        // SAFETY: the buffer is locked while drawn into, and each object released once.
        unsafe {
            // A failed writer is never ready again: AVAssetWriterStatusFailed.
            let status: isize = msg_send![&*self.writer, status];
            if status == 3 {
                return false;
            }
            let ready: bool = msg_send![&*self.input, isReadyForMoreMediaData];
            if !ready {
                return true;
            }
            let mut buffer = null_mut();
            if CVPixelBufferCreate(
                null(),
                self.width,
                self.height,
                PIXEL_FORMAT,
                null(),
                &mut buffer,
            ) != 0
            {
                return false;
            }
            CVPixelBufferLockBaseAddress(buffer, 0);
            let space = CGColorSpaceCreateDeviceRGB();
            let context = CGBitmapContextCreate(
                CVPixelBufferGetBaseAddress(buffer),
                self.width,
                self.height,
                8,
                CVPixelBufferGetBytesPerRow(buffer),
                space,
                BITMAP_INFO,
            );
            let drawn = !context.is_null();
            if drawn {
                let (width, height) = picture.size();
                let (width, height) = (width.max(1) as f64, height.max(1) as f64);
                let fit = (self.width as f64 / width).min(self.height as f64 / height);
                let (width, height) = (width * fit, height * fit);
                let mut all = NSRect::default();
                all.size.width = self.width as f64;
                all.size.height = self.height as f64;
                let mut within = NSRect::default();
                within.origin.x = (all.size.width - width) / 2.;
                within.origin.y = (all.size.height - height) / 2.;
                within.size.width = width;
                within.size.height = height;
                CGContextSetRGBFillColor(context, 0., 0., 0., 1.);
                CGContextFillRect(context, all);
                CGContextDrawImage(context, within, picture.0.as_ptr());
                CGContextRelease(context);
            }
            CGColorSpaceRelease(space);
            CVPixelBufferUnlockBaseAddress(buffer, 0);
            let appended: bool = drawn
                && msg_send![
                    &*self.adaptor,
                    appendPixelBuffer: buffer,
                    withPresentationTime: time(at)
                ];
            CVPixelBufferRelease(buffer);
            appended
        }
    }

    fn finish(self, end: Duration) -> Result<(), String> {
        let (done, finished) = mpsc::channel();
        let done = block2::RcBlock::new(move || {
            let _ = done.send(());
        });
        // SAFETY: the writer's own selectors; the block is copied by AVFoundation.
        unsafe {
            let _: () = msg_send![&*self.input, markAsFinished];
            let _: () = msg_send![&*self.writer, endSessionAtSourceTime: time(end)];
            let _: () = msg_send![&*self.writer, finishWritingWithCompletionHandler: &*done];
            if finished.recv_timeout(Duration::from_secs(30)).is_err() {
                return Err(FAILED.into());
            }
            let status: isize = msg_send![&*self.writer, status];
            // AVAssetWriterStatusCompleted
            if status == 2 {
                Ok(())
            } else {
                Err(failure(&self.writer))
            }
        }
    }
}

/// Writes every frame sent until the sender is dropped or `end` is set. No frame, no file.
fn write(
    path: &Path,
    rate: u16,
    frames: mpsc::Receiver<Frame>,
    end: &AtomicBool,
) -> Result<(), String> {
    let mut writer: Option<Writer> = None;
    let mut last = None;
    while !end.load(Ordering::Relaxed) {
        let frame = match frames.recv_timeout(Duration::from_millis(50)) {
            Ok(frame) => frame,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        objc2::rc::autoreleasepool(|_| -> Result<(), String> {
            if writer.is_none() {
                writer = Some(Writer::new(path, frame.picture.size(), rate)?);
            }
            let writer = writer.as_ref().ok_or(FAILED)?;
            // The first one opens the video, so it starts at the beginning.
            let at = if last.is_none() {
                Duration::ZERO
            } else {
                frame.at
            };
            if last.is_none_or(|last| at > last) {
                if !writer.append(&frame.picture, at) {
                    return Err(failure(&writer.writer));
                }
                last = Some(at);
            }
            Ok(())
        })?;
    }
    let (Some(writer), Some(last)) = (writer, last) else {
        return Err("Nothing was recorded: the page never drew.".into());
    };
    writer.finish(last + Duration::from_secs(1) / u32::from(rate.max(1)))
}

/// A file being written.
struct Running {
    end: Arc<AtomicBool>,
    /// Closed once its thread is done with the file.
    done: mpsc::Receiver<()>,
    path: PathBuf,
}

static RUNNING: Mutex<Vec<Running>> = Mutex::new(Vec::new());

fn running() -> std::sync::MutexGuard<'static, Vec<Running>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends every recording and waits for its file, at most `limit`. A file not finished by then
/// is removed: nothing can open half an MP4.
pub(crate) fn finish_all(limit: Duration) {
    let until = Instant::now() + limit;
    let all = std::mem::take(&mut *running());
    for one in &all {
        one.end.store(true, Ordering::Relaxed);
    }
    for one in all {
        let left = until.saturating_duration_since(Instant::now());
        if one.done.recv_timeout(left) == Err(mpsc::RecvTimeoutError::Timeout) {
            let _ = std::fs::remove_file(&one.path);
        }
    }
}

/// Where to send frames, and what became of the file once the sender is dropped.
pub(crate) fn start(
    path: PathBuf,
    rate: u16,
) -> (
    mpsc::SyncSender<Frame>,
    async_channel::Receiver<Result<PathBuf, String>>,
) {
    // Frames are large: the encoder falling behind drops them rather than queueing.
    let (frames, taken) = mpsc::sync_channel(2);
    let (done, result) = async_channel::bounded(1);
    let (alive, gone) = mpsc::channel();
    let end = Arc::new(AtomicBool::new(false));
    {
        let mut running = running();
        running.retain(|one| one.done.try_recv() == Err(mpsc::TryRecvError::Empty));
        running.push(Running {
            end: end.clone(),
            done: gone,
            path: path.clone(),
        });
    }
    std::thread::spawn(move || {
        let _alive: mpsc::Sender<()> = alive;
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .map_err(|error| format!("{FAILED} {error}"))
            .and_then(|()| write(&path, rate, taken, &end));
        if written.is_err() {
            let _ = std::fs::remove_file(&path);
        }
        let _ = done.try_send(written.map(|()| path));
    });
    (frames, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: usize, height: usize) -> Picture {
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGBitmapContextCreateImage(context: *mut c_void) -> *mut CgImageRef;
        }
        // SAFETY: a context with its own memory; the image is owned by the returned value.
        unsafe {
            let space = CGColorSpaceCreateDeviceRGB();
            let context =
                CGBitmapContextCreate(null_mut(), width, height, 8, 0, space, BITMAP_INFO);
            CGContextSetRGBFillColor(context, 0.2, 0.4, 0.8, 1.);
            let mut all = NSRect::default();
            all.size.width = width as f64;
            all.size.height = height as f64;
            CGContextFillRect(context, all);
            let image = Picture(NonNull::new(CGBitmapContextCreateImage(context)).unwrap());
            CGContextRelease(context);
            CGColorSpaceRelease(space);
            image
        }
    }

    #[test]
    fn frames_become_an_mp4_and_no_frames_leave_no_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("shots/recording.mp4");
        let (frames, result) = start(path.clone(), 30);
        for (index, (width, height)) in [(321, 241), (321, 241), (200, 300)].into_iter().enumerate()
        {
            frames
                .send(Frame {
                    picture: picture(width, height),
                    at: Duration::from_millis(100 * index as u64),
                })
                .unwrap();
        }
        drop(frames);
        assert_eq!(result.recv_blocking().unwrap(), Ok(path.clone()));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[4..8], b"ftyp");
        assert!(bytes.windows(4).any(|window| window == b"avc1"));

        let empty = folder.path().join("empty.mp4");
        let (frames, result) = start(empty.clone(), 60);
        drop(frames);
        assert!(result.recv_blocking().unwrap().is_err());
        assert!(!empty.exists());

        // A file that cannot be written says why, and takes no more frames.
        std::fs::write(folder.path().join("a-file"), "").unwrap();
        let (frames, result) = start(folder.path().join("a-file/recording.mp4"), 30);
        let why = result.recv_blocking().unwrap().unwrap_err();
        assert!(why.starts_with(FAILED) && why.len() > FAILED.len(), "{why}");
        let frame = Frame {
            picture: picture(64, 64),
            at: Duration::ZERO,
        };
        assert!(frames.send(frame).is_err());

        // Quitting finishes what is being written, though its sender is still held.
        let quit = folder.path().join("quit.mp4");
        let (frames, result) = start(quit.clone(), 30);
        frames
            .send(Frame {
                picture: picture(64, 64),
                at: Duration::ZERO,
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        finish_all(Duration::from_secs(3));
        assert_eq!(result.try_recv().unwrap(), Ok(quit.clone()));
        assert_eq!(&std::fs::read(&quit).unwrap()[4..8], b"ftyp");

        // One that does not finish in time is removed.
        let stuck = folder.path().join("stuck.mp4");
        std::fs::write(&stuck, "half").unwrap();
        let (_alive, gone) = mpsc::channel();
        running().push(Running {
            end: Arc::default(),
            done: gone,
            path: stuck.clone(),
        });
        finish_all(Duration::from_millis(10));
        assert!(!stuck.exists());
    }
}

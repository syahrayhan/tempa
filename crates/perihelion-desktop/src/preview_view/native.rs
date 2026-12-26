//! Bounded PDF rasterization and the local system decoder. No browser, upload,
//! external app launch, or executable content. The player opens only on click.
use super::{Content, PreviewKind};
#[cfg(target_os = "macos")]
use gpui_kit::{AppContext as _, Image, ImageFormat};
use gpui_kit::{Context, Window};
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::{fs::File, path::Path};

/// A typed PDF password: held in memory only, and never written by `Debug`.
#[derive(Clone, Default)]
pub(super) struct Password(Option<std::sync::Arc<std::ffi::CString>>);

impl Password {
    #[cfg(target_os = "macos")]
    fn as_ptr(&self) -> *const std::ffi::c_char {
        self.0
            .as_ref()
            .map_or(std::ptr::null(), |typed| typed.as_ptr())
    }

    pub(super) fn new(typed: &str) -> Self {
        Self(std::ffi::CString::new(typed).ok().map(std::sync::Arc::new))
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password")
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::{CString, c_char, c_void};
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt as _;
    use std::ptr::NonNull;

    unsafe extern "C" {
        fn perihelion_pdf_page(
            bytes: *const u8,
            len: usize,
            page: usize,
            password: *const c_char,
            marks: *const usize,
            mark_count: usize,
            count: *mut usize,
            out: *mut *mut c_void,
            out_len: *mut usize,
        ) -> i32;
        fn perihelion_pdf_text(
            bytes: *const u8,
            length: usize,
            password: *const c_char,
            limit: usize,
            output: *mut *mut c_void,
            out_length: *mut usize,
        ) -> i32;
        fn perihelion_preview_free(ptr: *mut c_void);
        fn perihelion_media_probe(path: *const c_char, video: i32, seconds: *mut f64) -> i32;
        fn perihelion_media_sheet(view: *mut c_void, path: *const c_char) -> i32;
        fn perihelion_wav_make(bytes: *const u8, length: usize) -> *mut c_void;
        fn perihelion_wav_play(ptr: *mut c_void) -> i32;
        fn perihelion_wav_pause(ptr: *mut c_void);
        fn perihelion_wav_seek(ptr: *mut c_void, seconds: f64);
        fn perihelion_wav_state(
            ptr: *mut c_void,
            position: *mut f64,
            duration: *mut f64,
            playing: *mut i32,
        );
        fn perihelion_wav_drop(ptr: *mut c_void);
    }

    // Kept on the UI entity, never transferred to a worker. Objective-C
    // retains the player exactly once and copies the original PCM input.
    pub(in crate::preview_view) struct WavPlayer(NonNull<c_void>);

    impl WavPlayer {
        pub(in crate::preview_view) fn new(bytes: &[u8]) -> Option<Self> {
            // SAFETY: input is valid through this synchronous copy; a non-null
            // pointer returns one retain to be consumed by Drop.
            NonNull::new(unsafe { perihelion_wav_make(bytes.as_ptr(), bytes.len()) }).map(Self)
        }
        pub(in crate::preview_view) fn state(&self) -> (f64, f64, bool) {
            let (mut position, mut duration, mut playing) = (0., 0., 0);
            // SAFETY: owned retained player and writable outputs.
            unsafe {
                perihelion_wav_state(self.0.as_ptr(), &mut position, &mut duration, &mut playing)
            };
            (position, duration, playing != 0)
        }
        pub(in crate::preview_view) fn play(&self) -> bool {
            // SAFETY: the retained player stays alive through the call.
            unsafe { perihelion_wav_play(self.0.as_ptr()) != 0 }
        }
        pub(in crate::preview_view) fn pause(&self) {
            // SAFETY: the retained player stays alive through the call.
            unsafe { perihelion_wav_pause(self.0.as_ptr()) }
        }
        pub(in crate::preview_view) fn seek(&self, seconds: f64) {
            // SAFETY: the retained player stays alive; the bridge bounds time.
            unsafe { perihelion_wav_seek(self.0.as_ptr(), seconds) }
        }
    }

    impl Drop for WavPlayer {
        fn drop(&mut self) {
            // SAFETY: consume this unique retain and stop playback.
            unsafe { perihelion_wav_drop(self.0.as_ptr()) }
        }
    }

    pub(super) fn pdf(file: File) -> Result<Content, String> {
        const CAP: u64 = 64 * 1024 * 1024;
        if file.metadata().map_err(|e| e.to_string())?.len() > CAP {
            return Err("PDF exceeds the 64 MiB in-app preview limit".into());
        }
        let mut bytes = Vec::new();
        file.take(CAP + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > CAP {
            return Err("PDF exceeds the 64 MiB in-app preview limit".into());
        }
        page(Arc::new(bytes), 1, &Password::default(), &[])
    }

    /// The text of each page, or why it can't be searched.
    pub(in crate::preview_view) fn text(
        bytes: &[u8],
        password: &Password,
    ) -> Result<Vec<String>, String> {
        /// As much as T3 Code searches.
        const CAP: usize = 4 * 1024 * 1024;
        let (mut output, mut length) = (std::ptr::null_mut(), 0usize);
        // SAFETY: the input is valid for the synchronous call. The bridge either
        // returns an owned malloc buffer on success or no buffer on failure.
        let rc = unsafe {
            perihelion_pdf_text(
                bytes.as_ptr(),
                bytes.len(),
                password.as_ptr(),
                CAP,
                &mut output,
                &mut length,
            )
        };
        if rc == 3 {
            return Err(
                "This PDF has too much text to search. Save it to search in another app.".into(),
            );
        }
        if rc != 0 || output.is_null() {
            return Err("Could not search this PDF.".into());
        }
        let all = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), length) };
        let mut pages: Vec<String> = all
            .split(|&byte| byte == 0)
            .map(|page| String::from_utf8_lossy(page).into_owned())
            .collect();
        // Every page ends with a zero byte.
        pages.pop();
        unsafe { perihelion_preview_free(output) };
        Ok(pages)
    }

    /// Page `index`, with `marks` painted: pairs of a start and a length in
    /// UTF-16 units of the page's text.
    pub(in crate::preview_view) fn page(
        bytes: Arc<Vec<u8>>,
        index: usize,
        password: &Password,
        marks: &[usize],
    ) -> Result<Content, String> {
        let (mut count, mut output, mut length) = (0usize, std::ptr::null_mut(), 0usize);
        // SAFETY: input is valid for the synchronous call. The bridge either
        // returns an owned malloc buffer on success or no buffer on failure.
        let rc = unsafe {
            perihelion_pdf_page(
                bytes.as_ptr(),
                bytes.len(),
                index,
                password.as_ptr(),
                marks.as_ptr(),
                marks.len() / 2,
                &mut count,
                &mut output,
                &mut length,
            )
        };
        if rc == 2 {
            return Ok(Content::Locked {
                bytes,
                wrong: password.0.is_some(),
            });
        }
        if rc != 0 || output.is_null() {
            return Err("Could not render this PDF page".into());
        }
        let png = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), length).to_vec() };
        unsafe { perihelion_preview_free(output) };
        Ok(Content::Pdf {
            bytes,
            index,
            count,
            password: password.clone(),
            image: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
        })
    }

    fn fs_path(path: &Path) -> Result<CString, String> {
        if !path.is_absolute() {
            return Err("Select an absolute local file".into());
        }
        CString::new(path.as_os_str().as_bytes()).map_err(|_| "Invalid local path".into())
    }
    pub(super) fn media(path: &Path, video: bool) -> Result<Content, String> {
        let p = fs_path(path)?;
        let mut seconds = 0.0f64;
        // SAFETY: p and seconds are valid for the duration of the synchronous probe.
        if unsafe { perihelion_media_probe(p.as_ptr(), i32::from(video), &mut seconds) } == 0 {
            return Err("No playable track: the codec is unsupported, the file is damaged, or it requires external media".into());
        }
        Ok(Content::Media {
            duration: (seconds.is_finite() && seconds >= 0.0).then_some(seconds as u64),
        })
    }
    pub(super) fn play(path: &Path, window: &Window) -> Result<(), String> {
        let p = fs_path(path)?;
        let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return Err("No native Mac window".into());
        };
        // SAFETY: the GPUI window's AppKit view is alive and we are on its UI thread.
        if unsafe { perihelion_media_sheet(handle.ns_view.as_ptr(), p.as_ptr()) } == 0 {
            return Err("Close the current dialog, then try the player again".into());
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(super) use mac::WavPlayer;

/// How long the video at `path` is, or why the player can't play it.
pub(crate) fn video_seconds(path: &Path) -> Result<Option<u64>, String> {
    match load(path, PreviewKind::Video)? {
        Content::Media { duration } => Ok(duration),
        _ => Err("Not a media file".into()),
    }
}

/// The player sheet over `window`.
pub(crate) fn play_video(path: &Path, window: &Window) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        mac::play(path, window)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, window);
        Err("In-app media preview requires macOS on this build.".into())
    }
}

pub(super) fn load(path: &Path, kind: PreviewKind) -> Result<Content, String> {
    #[cfg(target_os = "macos")]
    {
        match kind {
            PreviewKind::Pdf => pdf_from(File::open(path).map_err(|e| e.to_string())?),
            PreviewKind::Audio | PreviewKind::Video => mac::media(path, kind == PreviewKind::Video),
            _ => Err("Not a PDF or media file".into()),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, kind);
        Err(
            "In-app PDF and media preview requires macOS on this build. Use Open externally."
                .into(),
        )
    }
}

/// The text of each page of a PDF.
pub(super) fn text(bytes: &[u8], password: &Password) -> Result<Vec<String>, String> {
    #[cfg(target_os = "macos")]
    {
        mac::text(bytes, password)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bytes, password);
        Err("Could not search this PDF.".into())
    }
}

pub(super) fn pdf_from(file: File) -> Result<Content, String> {
    #[cfg(target_os = "macos")]
    {
        mac::pdf(file)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = file;
        Err("In-app PDF preview requires macOS on this build.".into())
    }
}

impl super::PreviewView {
    /// Tries the typed password on the locked PDF on show.
    pub(super) fn unlock_pdf(&mut self, typed: &str, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let Content::Locked { bytes, .. } = &self.content else {
                return;
            };
            let (bytes, password) = (bytes.clone(), Password::new(typed));
            let revision = self.revision;
            self._load_task = cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move { mac::page(bytes, 1, &password, &[]) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.revision == revision {
                        this.content = result.unwrap_or_else(Content::Failed);
                        cx.notify();
                    }
                });
            });
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (typed, cx);
        }
    }

    pub(super) fn pdf_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Content::Pdf { index, count, .. } = &self.content else {
            return;
        };
        let next = if forward {
            index.saturating_add(1)
        } else {
            index.saturating_sub(1)
        };
        if !(1..=*count).contains(&next) || self.pdf_loading {
            return;
        }
        self.pdf_show(next, cx);
    }

    /// Draws page `next`, with the matches of an open Find marked.
    pub(super) fn pdf_show(&mut self, next: usize, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let Content::Pdf {
                bytes, password, ..
            } = &self.content
            else {
                return;
            };
            let (bytes, password) = (bytes.clone(), password.clone());
            let marks = self.pdf_marks(next);
            let revision = self.revision;
            self.pdf_loading = true;
            self._load_task = cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move { mac::page(bytes, next, &password, &marks) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.revision == revision {
                        this.pdf_loading = false;
                        match result {
                            Ok(content) => {
                                this.status = None;
                                this.content = content;
                            }
                            Err(error) => this.status = Some(error),
                        }
                        cx.notify();
                    }
                });
            });
            cx.notify();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (next, cx);
        }
    }

    pub(super) fn play_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(path) = self.path.as_deref() {
            self.status = mac::play(path, window).err();
            cx.notify();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (window, cx);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn sample_pdf() -> Vec<u8> {
    tests::sample_pdf()
}
#[cfg(all(test, target_os = "macos"))]
pub(super) fn text_pdf(lines: &[&str]) -> Vec<u8> {
    tests::text_pdf(lines)
}

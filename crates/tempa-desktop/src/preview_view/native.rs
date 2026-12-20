//! Bounded PDF rasterization and the local system decoder. No browser, upload,
//! external app launch, or executable content. The player opens only on click.
use super::{Content, PreviewKind};
#[cfg(target_os = "macos")]
use gpui_kit::{AppContext as _, Image, ImageFormat};
use gpui_kit::{Context, Window};
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::{fs::File, path::Path};

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::{CString, c_char, c_void};
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt as _;

    unsafe extern "C" {
        fn tempa_pdf_page(
            bytes: *const u8,
            len: usize,
            page: usize,
            count: *mut usize,
            out: *mut *mut c_void,
            out_len: *mut usize,
        ) -> i32;
        fn tempa_preview_free(ptr: *mut c_void);
        fn tempa_media_probe(path: *const c_char, video: i32, seconds: *mut f64) -> i32;
        fn tempa_media_sheet(view: *mut c_void, path: *const c_char) -> i32;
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
        page(Arc::new(bytes), 1)
    }

    pub(super) fn page(bytes: Arc<Vec<u8>>, index: usize) -> Result<Content, String> {
        let (mut count, mut output, mut length) = (0usize, std::ptr::null_mut(), 0usize);
        // SAFETY: input is valid for the synchronous call. The bridge either
        // returns an owned malloc buffer on success or no buffer on failure.
        let rc = unsafe {
            tempa_pdf_page(
                bytes.as_ptr(),
                bytes.len(),
                index,
                &mut count,
                &mut output,
                &mut length,
            )
        };
        if rc == 2 {
            return Err("Password-protected PDF: open externally to unlock it".into());
        }
        if rc != 0 || output.is_null() {
            return Err("Could not render this PDF page".into());
        }
        let png = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), length).to_vec() };
        unsafe { tempa_preview_free(output) };
        Ok(Content::Pdf {
            bytes,
            index,
            count,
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
        if unsafe { tempa_media_probe(p.as_ptr(), i32::from(video), &mut seconds) } == 0 {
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
        if unsafe { tempa_media_sheet(handle.ns_view.as_ptr(), p.as_ptr()) } == 0 {
            return Err("Close the current dialog, then try the player again".into());
        }
        Ok(())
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
    pub(super) fn pdf_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let Content::Pdf {
                bytes,
                index,
                count,
                ..
            } = &self.content
            else {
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
            let bytes = bytes.clone();
            let revision = self.revision;
            self.pdf_loading = true;
            self._load_task = cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move { mac::page(bytes, next) })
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
            let _ = (forward, cx);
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

//! T3 Code's limits on what one message carries: 100 files, pictures of at most
//! 10 MiB each and 80 MiB together, other files of at most 2 GiB. A larger
//! picture is made smaller; a larger file goes as its path in the words.

use std::path::Path;

use super::*;
use crate::attachment_preview::{image_format, is_animated_file};
use image::{DynamicImage, ImageDecoder as _, ImageReader, codecs::jpeg::JpegEncoder};

const MAX_FILES: usize = 100;
const MIB: u64 = 1024 * 1024;
const MAX_IMAGE: u64 = 10 * MIB;
const MAX_IMAGES: u64 = 80 * MIB;
const MAX_FILE: u64 = 2048 * MIB;
/// A picture past this is refused rather than read into memory.
const MAX_SOURCE: u64 = 50 * MIB;

const TOO_MANY: &str = "You can attach up to 100 files per message.";
const TOO_MUCH: &str = "Pictures in one message can be 80 MiB together. Remove one to add more.";

/// The size of the picture at `path`; 0 for anything else.
fn image_bytes(path: &Path) -> u64 {
    if image_format(path).is_none() {
        return 0;
    }
    std::fs::metadata(path).map_or(0, |meta| if meta.is_file() { meta.len() } else { 0 })
}

/// Why a message with `files` can't be sent.
pub(super) fn over_limit(files: &[String], workdir: &Path) -> Option<&'static str> {
    if files.len() > MAX_FILES {
        return Some(TOO_MANY);
    }
    let images: u64 = files.iter().map(|f| image_bytes(&workdir.join(f))).sum();
    (images > MAX_IMAGES).then_some(TOO_MUCH)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// A copy of the picture at `path` that is at most `limit` bytes, in the folder
/// pastes go to. Transparency stays; an animation can't be made smaller.
fn shrink(path: &Path, limit: u64) -> Option<PathBuf> {
    let size = std::fs::metadata(path).ok()?.len();
    let gif = image_format(path) == Some(image::ImageFormat::Gif);
    if size > MAX_SOURCE || gif || is_animated_file(path) {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(512 * MIB);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);

    let alpha = picture.color().has_alpha();
    let mut scale = (limit as f64 / size as f64).sqrt().min(1.0);
    for _ in 0..8 {
        let side = |side: u32| ((f64::from(side) * scale) as u32).max(1);
        let small = picture.thumbnail(side(picture.width()), side(picture.height()));
        let mut bytes = std::io::Cursor::new(Vec::new());
        if alpha {
            small.write_to(&mut bytes, image::ImageFormat::Png).ok()?;
        } else {
            small
                .to_rgb8()
                .write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, 85))
                .ok()?;
        }
        let bytes = bytes.into_inner();
        if bytes.len() as u64 <= limit {
            let dir = crate::attachment_preview::pasted_root().join(ItemId::generate().to_string());
            std::fs::create_dir_all(&dir).ok()?;
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let to = dir.join(format!("{stem}.{}", if alpha { "png" } else { "jpg" }));
            std::fs::write(&to, bytes).ok()?;
            return Some(to);
        }
        scale *= 0.8;
    }
    None
}

impl Workspace {
    /// Says so and keeps the message when it carries too much.
    pub(super) fn refuses_attachments(&mut self, files: &[String], cx: &mut Context<Self>) -> bool {
        let Some(open) = &self.open else { return false };
        let refused = over_limit(files, &open.workdir);
        if let Some(why) = refused {
            self.notice = Some(why.into());
            cx.notify();
        }
        refused.is_some()
    }

    /// Adds `paths`, within the limits, to the draft of `thread`, on screen or
    /// not. A folder is attached as its path.
    pub(super) fn attach_to_draft(
        &mut self,
        thread: &ThreadId,
        paths: &[PathBuf],
        workdir: &Path,
        pasted: bool,
        cx: &mut Context<Self>,
    ) {
        let on_screen = self.open.as_ref().is_some_and(|o| &o.thread.id == thread);
        let (files, origins, mut text) = if on_screen {
            (&mut self.attached_files, &mut self.attachment_origins, None)
        } else if self
            .engine
            .store()
            .get_thread(thread)
            .is_ok_and(|found| found.is_some())
        {
            let draft = self.drafts.entry(thread.clone()).or_default();
            (
                &mut draft.files,
                &mut draft.attachment_origins,
                Some(&mut draft.text),
            )
        } else {
            return;
        };
        let waiting = self.paste.attaching.get(thread).copied().unwrap_or(0);
        let mut images: u64 = files.iter().map(|f| image_bytes(&workdir.join(f))).sum();
        let (mut refused, mut large, mut by_path) = (None, Vec::new(), Vec::new());
        for path in paths {
            if files.contains(&attachment_label(path, workdir)) {
                continue;
            }
            if files.len() + large.len() + waiting >= MAX_FILES {
                refused = Some(TOO_MANY.to_owned());
                continue;
            }
            let size = std::fs::metadata(path).map_or(0, |m| if m.is_file() { m.len() } else { 0 });
            let picture = image_format(path).is_some();
            if picture && size > MAX_IMAGE {
                large.push(path.clone());
                continue;
            }
            if picture && images + size > MAX_IMAGES {
                refused = Some(TOO_MUCH.to_owned());
                continue;
            }
            if size > MAX_FILE {
                refused = Some(format!(
                    "'{}' is larger than 2 GiB, so its path was added to the message.",
                    file_name(path)
                ));
                by_path.push(mention_ref(&path.to_string_lossy()));
                continue;
            }
            images += if picture { size } else { 0 };
            composer_attachments::add_attachment(files, origins, path, workdir, pasted);
        }
        if let Some(text) = &mut text {
            for path in by_path.drain(..) {
                text.push_str(if text.is_empty() { "" } else { " " });
                text.push_str(&path);
            }
        }
        if !by_path.is_empty() {
            let added = by_path.join(" ");
            let window = self.window_handle;
            let this = cx.entity();
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.append_to_composer(&added, window, cx))
                });
            });
        }
        if let Some(why) = refused {
            self.notice = Some(why.into());
        }
        for path in large {
            self.shrink_then_attach(thread.clone(), path, workdir.to_path_buf(), cx);
        }
        cx.notify();
    }

    fn shrink_then_attach(
        &mut self,
        thread: ThreadId,
        path: PathBuf,
        workdir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        *self.paste.attaching.entry(thread.clone()).or_default() += 1;
        cx.spawn(async move |this, cx| {
            let source = path.clone();
            let small = cx
                .background_spawn(async move { shrink(&source, MAX_IMAGE) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.attached(&thread);
                match small {
                    Some(small) => this.attach_to_draft(&thread, &[small], &workdir, true, cx),
                    None => {
                        this.notice = Some(
                            format!(
                                "'{}' is too large to attach, even after compression.",
                                file_name(&path)
                            )
                            .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::TestAppContext;

    /// A file of `len` bytes that takes no room on the disk.
    fn sized(dir: &Path, name: &str, len: u64) -> PathBuf {
        let path = dir.join(name);
        std::fs::File::create(&path).unwrap().set_len(len).unwrap();
        path
    }

    #[test]
    fn a_large_picture_is_made_smaller() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("noise.png");
        let noise = image::RgbImage::from_fn(600, 600, |x, y| {
            let n = (x * 7919 + y * 104_729).wrapping_mul(2_654_435_761);
            image::Rgb(n.to_le_bytes()[1..].try_into().unwrap())
        });
        noise.save(&path).unwrap();
        let limit = 60_000;
        assert!(std::fs::metadata(&path).unwrap().len() > limit);
        let small = shrink(&path, limit).unwrap();
        assert!(std::fs::metadata(&small).unwrap().len() <= limit);
        assert_eq!(small.file_name().unwrap(), "noise.jpg");
        assert!(image::open(&small).unwrap().width() < 600);
        assert_eq!(
            shrink(&sized(dir.path(), "a.gif", 11 * MIB), MAX_IMAGE),
            None
        );
    }

    #[gpui_kit::test]
    fn what_passes_a_limit_is_not_attached(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = tempfile::tempdir().unwrap();
        let many: Vec<PathBuf> = (0..101)
            .map(|n| sized(dir.path(), &format!("{n}.txt"), 1))
            .collect();
        let pictures: Vec<PathBuf> = (0..9)
            .map(|n| sized(dir.path(), &format!("{n}.png"), MAX_IMAGE))
            .collect();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                let workdir = view.open.as_ref().unwrap().workdir.clone();
                view.attach_to_draft(&ids[0], &pictures, &workdir, false, cx);
                assert_eq!(view.attached_files.len(), 8);
                assert_eq!(view.notice.as_deref(), Some(TOO_MUCH));
                view.attached_files.clear();
                view.attach_to_draft(&ids[0], &many, &workdir, false, cx);
                assert_eq!(view.attached_files.len(), MAX_FILES);
                assert_eq!(view.notice.as_deref(), Some(TOO_MANY));
                // A folder is one attachment, whatever it holds.
                view.attached_files.clear();
                view.attach_to_draft(&ids[0], &[dir.path().into()], &workdir, false, cx);
                assert_eq!(view.attached_files.len(), 1);
                view.attached_files = many.iter().map(|p| p.display().to_string()).collect();
                view.composer
                    .update(cx, |input, cx| input.set_value("go", w, cx));
                assert!(!view.send(w, cx));
            });
        })
        .unwrap();
    }
}

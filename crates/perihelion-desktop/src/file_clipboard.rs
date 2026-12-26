//! Puts a file itself on the clipboard, so Finder, Explorer or a Linux file
//! manager can paste it.

use std::path::{Path, PathBuf};

use gpui_kit::{App, AppContext as _, Task};

const MISSING: &str = "The file is no longer there.";

/// Copies the file at `path`; the error is a sentence to show.
pub(crate) fn copy_file(path: PathBuf, cx: &mut App) -> Task<Result<(), String>> {
    let found = cx.background_spawn({
        let path = path.clone();
        async move { path.is_file() }
    });
    cx.spawn(async move |cx| {
        if !found.await {
            return Err(MISSING.into());
        }
        // The Mac's pasteboard is written from the main thread; the others run a program.
        #[cfg(target_os = "macos")]
        {
            let _ = cx;
            write(&objc2_app_kit::NSPasteboard::generalPasteboard(), &path)
        }
        #[cfg(not(target_os = "macos"))]
        cx.background_spawn(async move { write(&path) }).await
    })
}

/// Saves a copy of `source` where the user says, starting in Downloads or else in
/// `fallback`; the error is a sentence to show.
pub(crate) fn save_copy(
    source: PathBuf,
    fallback: &Path,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let folder = downloads().unwrap_or_else(|| fallback.to_owned());
    let chosen = cx.prompt_for_new_path(&folder, Some(&name));
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(target))) = chosen.await else {
            return Ok(());
        };
        cx.background_spawn(async move { perihelion_engine::copy_file_over(&source, &target) })
            .await
            .map_err(|error| format!("Can't save the file: {error}"))
    })
}

fn downloads() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let downloads = Path::new(&home).join("Downloads");
    downloads.is_dir().then_some(downloads)
}

#[cfg(target_os = "macos")]
fn write(board: &objc2_app_kit::NSPasteboard, path: &Path) -> Result<(), String> {
    use objc2::runtime::ProtocolObject;
    use objc2_foundation::{NSArray, NSString, NSURL};

    let path = path.to_str().ok_or("The file's name can't be copied.")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    board.clearContents();
    let written = board.writeObjects(&NSArray::from_retained_slice(&[
        ProtocolObject::from_retained(url),
    ]));
    written
        .then_some(())
        .ok_or_else(|| "The clipboard did not take the file.".into())
}

#[cfg(windows)]
fn write(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;

    // The path goes through the environment, never into the command text.
    let done = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Set-Clipboard -LiteralPath $env:PERIHELION_COPY_PATH",
        ])
        .env("PERIHELION_COPY_PATH", path)
        .creation_flags(0x0800_0000)
        .status()
        .map_err(|error| error.to_string())?;
    done.success()
        .then_some(())
        .ok_or_else(|| "The clipboard did not take the file.".into())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn write(path: &Path) -> Result<(), String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let url = url::Url::from_file_path(path).map_err(|()| "The file's name can't be copied.")?;
    let programs: [(&str, &[&str]); 2] = [
        ("wl-copy", &["--type", "text/uri-list"]),
        ("xclip", &["-selection", "clipboard", "-t", "text/uri-list"]),
    ];
    for (program, args) in programs {
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut input| writeln!(input, "{url}\r").is_ok());
        if child.wait().is_ok_and(|status| status.success()) && sent {
            return Ok(());
        }
    }
    Err("Copying a file needs wl-copy or xclip.".into())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn the_file_itself_goes_on_the_pasteboard() {
        let file = tempfile::NamedTempFile::new().unwrap();
        // A pasteboard of its own: the user's clipboard stays.
        let board = objc2_app_kit::NSPasteboard::pasteboardWithUniqueName();
        write(&board, file.path()).unwrap();
        let held = board
            .stringForType(unsafe { objc2_app_kit::NSPasteboardTypeFileURL })
            .unwrap()
            .to_string();
        assert!(held.starts_with("file://"), "{held}");
    }
}

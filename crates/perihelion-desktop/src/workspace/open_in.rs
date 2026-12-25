//! Opening the chat's folder in an editor that is installed on this computer.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// An editor Perihelion knows how to start on a folder.
#[derive(Debug, PartialEq)]
pub(crate) struct Editor {
    pub label: &'static str,
    /// Its macOS app bundle, without `.app`.
    app: &'static str,
    /// Its command on Windows and Linux.
    program: &'static str,
}

const EDITORS: &[Editor] = &[
    editor("Cursor", "Cursor", "cursor"),
    editor("VS Code", "Visual Studio Code", "code"),
    editor(
        "VS Code Insiders",
        "Visual Studio Code - Insiders",
        "code-insiders",
    ),
    editor("VSCodium", "VSCodium", "codium"),
    editor("Zed", "Zed", "zed"),
    editor("Windsurf", "Windsurf", "windsurf"),
    editor("Antigravity", "Antigravity", "antigravity"),
    editor("Sublime Text", "Sublime Text", "subl"),
    editor("IntelliJ IDEA", "IntelliJ IDEA", "idea"),
    editor("WebStorm", "WebStorm", "webstorm"),
    editor("PyCharm", "PyCharm", "pycharm"),
    editor("RustRover", "RustRover", "rustrover"),
    editor("GoLand", "GoLand", "goland"),
    editor("Android Studio", "Android Studio", "studio"),
    editor("Xcode", "Xcode", "xed"),
];

const fn editor(label: &'static str, app: &'static str, program: &'static str) -> Editor {
    Editor {
        label,
        app,
        program,
    }
}

/// The folders apps or commands are looked up in.
fn search_dirs() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").map(|home| Path::new(&home).join("Applications"));
        [Some("/Applications".into()), home]
            .into_iter()
            .flatten()
            .collect()
    } else {
        std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default()
    }
}

fn find_in(editor: &Editor, dirs: &[PathBuf]) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(target_os = "macos") {
        vec![format!("{}.app", editor.app)]
    } else if cfg!(windows) {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|extension| format!("{}.{extension}", editor.program))
            .collect()
    } else {
        vec![editor.program.to_owned()]
    };
    dirs.iter()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| path.exists())
}

type Installed = Vec<(&'static Editor, PathBuf)>;

static INSTALLED: OnceLock<Installed> = OnceLock::new();

/// The editors on this computer, none until [`find_installed`] ran.
pub(crate) fn installed() -> &'static [(&'static Editor, PathBuf)] {
    INSTALLED.get().map_or(&[], Vec::as_slice)
}

/// Looks the editors up once per run. Reads the disk, so call it off the UI
/// thread.
pub(crate) fn find_installed() {
    INSTALLED.get_or_init(|| {
        let dirs = search_dirs();
        EDITORS
            .iter()
            .filter_map(|editor| Some((editor, find_in(editor, &dirs)?)))
            .collect()
    });
}

/// Starts the editor at `path` on `folder` and waits for the launcher, so call
/// it off the UI thread.
pub(crate) fn open(path: &Path, folder: &Path) -> std::io::Result<()> {
    let status = if cfg!(target_os = "macos") {
        Command::new("open")
            .arg("-a")
            .arg(path)
            .arg(folder)
            .status()
    } else {
        Command::new(path).arg(folder).status()
    }?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("it ended with {status}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_editors_that_exist_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let zed = EDITORS.iter().find(|editor| editor.label == "Zed").unwrap();
        let dirs = [dir.path().to_path_buf()];
        assert_eq!(find_in(zed, &dirs), None);
        let name = if cfg!(target_os = "macos") {
            "Zed.app"
        } else if cfg!(windows) {
            "zed.exe"
        } else {
            "zed"
        };
        std::fs::write(dir.path().join(name), "").unwrap();
        assert_eq!(find_in(zed, &dirs), Some(dir.path().join(name)));
    }
}

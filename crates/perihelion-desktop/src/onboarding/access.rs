//! Optional access checks: the folders macOS guards behind a
//! consent prompt, and the command-line tools Perihelion runs.
//!
//! Every check here blocks (a folder read can wait on the macOS prompt, a tool
//! lookup can wait on the login shell), so callers run them off the UI thread.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;

/// A folder macOS only lets an app read after the user agrees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardedFolder {
    /// Folder name under the home directory.
    pub name: &'static str,
    pub icon: IconName,
}

/// The home folders behind macOS's "Files and Folders" consent.
pub const GUARDED_FOLDERS: [GuardedFolder; 3] = [
    GuardedFolder {
        name: "Desktop",
        icon: IconName::Monitor,
    },
    GuardedFolder {
        name: "Documents",
        icon: IconName::FileText,
    },
    GuardedFolder {
        name: "Downloads",
        icon: IconName::Download,
    },
];

/// Where a folder check stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderAccess {
    /// Not checked: reading it could open the macOS prompt, so Perihelion waits
    /// for the user to ask.
    NotAsked,
    /// Reading it now (macOS may be showing its prompt).
    Asking,
    Allowed,
    /// The system refused the read.
    Blocked,
    /// The folder does not exist.
    Missing,
    /// Any other read error, with its message.
    Failed(String),
}

impl FolderAccess {
    pub fn label(&self) -> &str {
        match self {
            Self::NotAsked => "Not asked yet",
            Self::Asking => "Waiting for macOS…",
            Self::Allowed => "Allowed",
            Self::Blocked => "Blocked",
            Self::Missing => "No such folder",
            Self::Failed(_) => "Couldn't check",
        }
    }
}

/// Reads `dir` once. On macOS the first read of a guarded folder is what
/// makes the system ask the user, so this is both the request and the check.
pub fn request_folder(dir: &Path) -> FolderAccess {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => {
            // Reading one entry is what the consent guards, not the open.
            match entries.next() {
                Some(Err(error)) if error.kind() == ErrorKind::PermissionDenied => {
                    FolderAccess::Blocked
                }
                _ => FolderAccess::Allowed,
            }
        }
        Err(error) => match error.kind() {
            ErrorKind::NotFound => FolderAccess::Missing,
            ErrorKind::PermissionDenied => FolderAccess::Blocked,
            // macOS reports a refused consent as EPERM, which std maps to
            // PermissionDenied; anything else is shown as is.
            _ => FolderAccess::Failed(error.to_string()),
        },
    }
}

/// `name` under the user's home folder.
pub fn home_folder(name: &str) -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(name))
}

/// A command-line tool Perihelion runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tool {
    pub program: &'static str,
    pub label: &'static str,
    /// What Perihelion uses it for.
    pub purpose: &'static str,
    /// Perihelion can't work without it.
    pub required: bool,
    /// How to install it, shown when it is missing.
    pub install: &'static str,
}

pub const TOOLS: [Tool; 2] = [
    Tool {
        program: "git",
        label: "Git",
        purpose: "Worktrees, checkpoints, diffs and commits",
        required: true,
        install: if cfg!(target_os = "macos") {
            "xcode-select --install"
        } else {
            "Install git with your package manager"
        },
    },
    Tool {
        program: "gh",
        label: "GitHub CLI",
        purpose: "Opening and tracking pull requests",
        required: false,
        install: if cfg!(target_os = "macos") {
            "brew install gh"
        } else {
            "See cli.github.com"
        },
    },
];

/// Finds `tool` on the login shell's `PATH`. Blocks on the login shell.
pub fn find_tool(tool: &Tool) -> Option<PathBuf> {
    perihelion_acp::resolve_program(tool.program)
}

/// The System Settings pane for files and folders (macOS only).
pub const FILES_AND_FOLDERS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";
/// The System Settings pane for notifications (macOS only).
pub const NOTIFICATIONS_URL: &str = "x-apple.systempreferences:com.apple.preference.notifications";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_readable_folder_is_allowed_and_a_missing_one_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        assert_eq!(request_folder(dir.path()), FolderAccess::Allowed);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(request_folder(empty.path()), FolderAccess::Allowed);
        assert_eq!(
            request_folder(&dir.path().join("nope")),
            FolderAccess::Missing
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_is_blocked() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let access = request_folder(&locked);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root reads anything, so only check the refusal as a normal user.
        if access != FolderAccess::Allowed {
            assert_eq!(access, FolderAccess::Blocked);
        }
    }

    #[test]
    fn git_is_the_only_required_tool() {
        let required: Vec<_> = TOOLS.iter().filter(|t| t.required).collect();
        assert_eq!(required.len(), 1);
        assert_eq!(required[0].program, "git");
        for folder in GUARDED_FOLDERS {
            assert!(home_folder(folder.name).is_some_and(|p| p.ends_with(folder.name)));
        }
    }
}

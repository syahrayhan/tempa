//! History operations must return before startup hooks, providers or the GUI.
use perihelion_engine::database_path;
use perihelion_engine::history_backup::{self, HistoryCounts};
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};

const USAGE: &str = "Local chat history backup (text only)
  perihelion history-export --include-private-text NEW.json
  perihelion history-inspect BACKUP.json
  perihelion history-restore BACKUP.json NEW_PROFILE_DIRECTORY

Export reads the current PERIHELION_DATA_DIR or default profile. This plaintext file
includes completed user and assistant messages, project names, and chat titles.
They can contain secrets. Save it somewhere private. File paths, attachments,
tool logs, accounts, providers, sessions, and settings are not restored.
The chats of an agent's subagents are left out.
Inspect validates the file and prints counts only. Restore creates a new,
detached profile outside the current and default profile directories.
It never opens the desktop or starts an agent and cannot overwrite an existing path.";

fn new_path(path: &Path) -> std::io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("choose a new name in an existing directory"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent.canonicalize()?.join(name))
}

fn resolved_base(path: &Path) -> PathBuf {
    if let Ok(existing) = path.canonicalize() {
        return existing;
    }
    // An ancestor may be a symlink (e.g. /var on macOS), even if the
    // final profile path does not exist yet.
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => resolved_base(parent).join(name),
        _ if path.as_os_str().is_empty() => Path::new(".")
            .canonicalize()
            .unwrap_or_else(|_| path.into()),
        _ => path.into(),
    }
}

fn inside_profile(path: &Path, base: &Path) -> bool {
    let base = resolved_base(base);
    if path.starts_with(&base) {
        return true;
    }
    // Account for alternate spelling on case-insensitive volumes, including a
    // default profile that hasn't been created. Conservatively reject an ASCII
    // case-only variant even on case-sensitive volumes in this explicit CLI.
    if cfg!(any(target_os = "macos", windows))
        && path.ancestors().any(|p| {
            p.to_string_lossy()
                .eq_ignore_ascii_case(&base.to_string_lossy())
        })
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // When the profile exists, compare identity, not just spelling (for
        // example a case/decomposition alias on an APFS volume).
        if let Ok(base) = std::fs::metadata(&base) {
            return path.ancestors().any(|p| {
                std::fs::metadata(p).is_ok_and(|m| m.dev() == base.dev() && m.ino() == base.ino())
            });
        }
    }
    false
}

#[derive(Debug, Eq, PartialEq)]
enum CommandOutput {
    Help,
    Summary(&'static str, HistoryCounts),
}

fn command(
    args: &[OsString],
    data_dir: &Path,
    default_dirs: &[PathBuf],
) -> anyhow::Result<Option<CommandOutput>> {
    let Some(first) = args.first().and_then(|arg| arg.to_str()) else {
        return Ok(None);
    };
    if !matches!(
        first,
        "history-export" | "history-inspect" | "history-restore" | "history-help"
    ) {
        return Ok(None);
    }
    let result = match (first, &args[1..]) {
        ("history-export", [consent, destination])
            if consent == OsStr::new("--include-private-text") =>
        {
            let counts = history_backup::export(&database_path(data_dir), Path::new(destination))?;
            ("Exported plaintext history; keep it private", counts)
        }
        ("history-inspect", [archive]) if archive != OsStr::new("--help") => (
            "Validated local history",
            history_backup::inspect(Path::new(archive))?,
        ),
        ("history-restore", [archive, dest]) => {
            let dest = new_path(Path::new(dest))?;
            // Every default one: chats in a folder that is not used yet would take the
            // place of those in the one that is.
            let mut profiles = default_dirs.iter().map(PathBuf::as_path).chain([data_dir]);
            if profiles.any(|profile| inside_profile(&dest, profile)) {
                anyhow::bail!(
                    "choose a new folder outside the current and default Perihelion profiles"
                );
            }
            let counts = history_backup::restore(Path::new(archive), &dest)?;
            ("Restored archived chats to a new, detached profile", counts)
        }
        _ => return Ok(Some(CommandOutput::Help)),
    };
    Ok(Some(CommandOutput::Summary(result.0, result.1)))
}

pub(super) fn dispatch(args: &[OsString], data_dir: &Path, default_dirs: &[PathBuf]) {
    let code = match command(args, data_dir, default_dirs) {
        Ok(None) => return,
        Ok(Some(CommandOutput::Help)) => {
            if args.first().is_some_and(|arg| arg == "history-help")
                || args.get(1).is_some_and(|arg| arg == "--help")
            {
                let _ = writeln!(std::io::stdout(), "{USAGE}");
                0
            } else {
                let _ = writeln!(std::io::stderr(), "{USAGE}");
                2
            }
        }
        Ok(Some(CommandOutput::Summary(label, counts))) => {
            let _ = writeln!(
                std::io::stdout(),
                "{label}: {} project(s), {} chat(s), {} message(s).",
                counts.projects,
                counts.chats,
                counts.messages
            );
            0
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "Perihelion history: {error}");
            1
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_export_requires_explicit_private_text_consent() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        let args = ["history-export", "missing.json"].map(OsString::from);
        let result = command(&args, path, &[]).unwrap().unwrap();
        assert_eq!(result, CommandOutput::Help);
        assert!(!path.join("perihelion.db").exists());
    }

    #[test]
    fn history_import_rejects_current_and_default_profile_paths() {
        let temp = tempfile::tempdir().unwrap();
        let current = temp.path().join("current");
        let defaults = ["Perihelion", "Tempa"].map(|name| temp.path().join(name));
        std::fs::create_dir(&current).unwrap();
        let nested = current.join("nested");
        for destination in [&current, &defaults[0], &defaults[1], &nested] {
            let args = [
                OsString::from("history-restore"),
                OsString::from("missing.json"),
                destination.as_os_str().to_owned(),
            ];
            let error = command(&args, &current, &defaults).unwrap_err();
            assert!(error.to_string().contains("outside"));
        }
        assert!(!nested.exists());
        assert!(!defaults.iter().any(|default| default.exists()));
    }

    #[cfg(unix)]
    #[test]
    fn history_import_rejects_symlinked_parent_into_live_profile() {
        let temp = tempfile::tempdir().unwrap();
        let current = temp.path().join("current");
        std::fs::create_dir(&current).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&current, &alias).unwrap();
        let args = [
            OsString::from("history-restore"),
            OsString::from("missing.json"),
            alias.join("new-profile").into_os_string(),
        ];
        let error = command(&args, &current, &[]).unwrap_err();
        assert!(error.to_string().contains("outside"));
        assert!(!current.join("new-profile").exists());
    }
}

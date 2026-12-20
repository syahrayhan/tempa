//! History operations must return before startup hooks, providers or the GUI.
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use tempa_engine::history_backup::{self, HistoryCounts};

const USAGE: &str = "Local chat history backup (text only)
  tempa history-export --include-private-text NEW.json
  tempa history-inspect BACKUP.json
  tempa history-restore BACKUP.json NEW_PROFILE_DIRECTORY

Export reads the current TEMPA_DATA_DIR or default profile. This plaintext file
includes completed user and assistant messages, project names, and chat titles.
They can contain secrets. Save it somewhere private. File paths, attachments,
tool logs, accounts, providers, sessions, and settings are not restored.
Inspect validates the file and prints counts only. Restore creates a new,
detached profile outside the current and default profile directories.
It never starts Tempa or an agent and cannot overwrite an existing path.";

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

#[derive(Debug, Eq, PartialEq)]
enum CommandOutput {
    Help,
    Summary(&'static str, HistoryCounts),
}

fn command(
    args: &[OsString],
    data_dir: &Path,
    default_dir: &Path,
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
            let counts =
                history_backup::export(&data_dir.join("tempa.db"), Path::new(destination))?;
            ("Exported plaintext history; keep it private", counts)
        }
        ("history-inspect", [archive]) if archive != OsStr::new("--help") => (
            "Validated local history",
            history_backup::inspect(Path::new(archive))?,
        ),
        ("history-restore", [archive, dest]) => {
            let dest = new_path(Path::new(dest))?;
            if dest.starts_with(resolved_base(data_dir))
                || dest.starts_with(resolved_base(default_dir))
            {
                anyhow::bail!("choose a new folder outside the current and default Tempa profiles");
            }
            let counts = history_backup::restore(Path::new(archive), &dest)?;
            ("Restored archived chats to a new, detached profile", counts)
        }
        _ => return Ok(Some(CommandOutput::Help)),
    };
    Ok(Some(CommandOutput::Summary(result.0, result.1)))
}

pub(super) fn dispatch(args: &[OsString], data_dir: &Path, default_dir: &Path) {
    let code = match command(args, data_dir, default_dir) {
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
            let _ = writeln!(std::io::stderr(), "Tempa history: {error}");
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
        let result = command(&args, path, path).unwrap().unwrap();
        assert_eq!(result, CommandOutput::Help);
        assert!(!path.join("tempa.db").exists());
    }

    #[test]
    fn history_import_rejects_current_and_default_profile_paths() {
        let temp = tempfile::tempdir().unwrap();
        let current = temp.path().join("current");
        let default = temp.path().join("default");
        for destination in [&current, &default] {
            let args = [
                OsString::from("history-restore"),
                OsString::from("missing.json"),
                destination.as_os_str().to_owned(),
            ];
            let error = command(&args, &current, &default).unwrap_err();
            assert!(error.to_string().contains("outside"));
            assert!(!destination.exists());
        }
    }
}

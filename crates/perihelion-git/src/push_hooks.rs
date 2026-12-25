//! What a push would run, for the card that asks to allow it. Only looks.

use std::path::Path;

use crate::Result;
use crate::git::Git;

/// Characters of a name from the repository that are shown.
const SHOWN_CHARS: usize = 120;

/// Whether the shell command pushes, or opens a pull request (which pushes).
pub fn asks_to_push(command: &str) -> bool {
    command.split([';', '&', '|', '\n', '(', ')']).any(|part| {
        let mut words = part
            .split_whitespace()
            .map(|word| word.trim_matches(['`', '"', '\'']))
            // `NAME=value git push`.
            .skip_while(|word| word.contains('=') && !word.starts_with('-'));
        let program = words.next().and_then(|word| word.rsplit('/').next());
        match program {
            Some("git") => {
                while let Some(word) = words.next() {
                    match word {
                        "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                            words.next();
                        }
                        flag if flag.starts_with('-') => {}
                        subcommand => return subcommand == "push",
                    }
                }
                false
            }
            Some("gh" | "glab") => {
                matches!(words.next(), Some("pr" | "mr")) && words.next() == Some("create")
            }
            _ => false,
        }
    })
}

/// The `pre-push` hook a push from `dir` runs, through `core.hooksPath` too, relative to the
/// checkout when it is inside it. The name is the repository's: it is cut and made printable.
///
/// # Errors
/// When `dir` is not in a repository.
pub fn pre_push_hook(dir: &Path) -> Result<Option<String>> {
    let top = Git::new(dir, ["rev-parse", "--show-toplevel"])
        .run()?
        .text();
    let top = Path::new(&top);
    let path = Git::new(top, ["rev-parse", "--git-path", "hooks/pre-push"])
        .run()?
        .text();
    let hook = top.join(path);
    // Git runs only a file, and on Unix only an executable one.
    let runs = std::fs::metadata(&hook).is_ok_and(|meta| {
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt as _;
            meta.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = true;
        meta.is_file() && executable
    });
    Ok(runs.then(|| shown(&hook.strip_prefix(top).unwrap_or(&hook).to_string_lossy())))
}

/// `text` on one line, without characters that hide or reorder it, the end kept when long.
fn shown(text: &str) -> String {
    let clean: Vec<char> = text
        .chars()
        .map(|c| match c {
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                '\u{fffd}'
            }
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect();
    match clean.len().checked_sub(SHOWN_CHARS) {
        Some(over) if over > 0 => std::iter::once('…')
            .chain(clean[over + 1..].iter().copied())
            .collect(),
        _ => clean.into_iter().collect(),
    }
}

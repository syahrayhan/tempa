//! Cloning a repository from a URL the user typed: URL checks, progress,
//! cancel, and the SSH/HTTPS fallback.
//!
//! The URL is untrusted. It is never passed through a shell, only the `file`,
//! `git`, `http`, `https` and `ssh` transports are allowed, and no password in
//! it reaches an error message, a log line or the clone's configuration.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git::Git;
use crate::{Error, Result};

/// The part of a clone git is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneStage {
    Starting,
    Counting,
    Receiving,
    Resolving,
    CheckingOut,
}

impl CloneStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "Starting",
            Self::Counting => "Counting objects",
            Self::Receiving => "Receiving objects",
            Self::Resolving => "Resolving deltas",
            Self::CheckingOut => "Checking out files",
        }
    }
}

/// How far a clone has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloneProgress {
    pub stage: CloneStage,
    pub percent: Option<u8>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidInput(message.into())
}

/// Splits `scheme://` off `url`; `None` for scp-like and local paths.
fn split_scheme(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let plain = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    plain.then_some((scheme, rest))
}

/// `(user@host, path)` of an scp-like `user@host:path`.
fn split_scp(url: &str) -> Option<(&str, &str)> {
    if url.contains("://") {
        return None;
    }
    // Brackets hold an IPv6 host, whose colons are not the separator.
    let from = url.find(']').unwrap_or(0);
    let colon = from + url[from..].find(':')?;
    let (host, path) = (&url[..colon], &url[colon + 1..]);
    (!host.is_empty() && !host.contains('/') && !path.is_empty()).then_some((host, path))
}

/// The URL to give git for what the user typed: trimmed, a repository web page
/// turned into its clone URL, and `~/` expanded.
///
/// # Errors
/// [`Error::InvalidInput`] for an empty URL, one that starts with `-`, one that
/// names a command transport (`ext::`, `fd::`) or a scheme other than `file`,
/// `git`, `http`, `https` and `ssh`, and a relative path.
pub fn parse_clone_url(input: &str) -> Result<String> {
    let url = input.trim();
    // A pasted `git clone <url>` is what people often have on the clipboard.
    let url = url.strip_prefix("git clone ").map_or(url, str::trim);
    if url.is_empty() {
        return Err(invalid("Enter a repository URL."));
    }
    if url.starts_with('-') {
        return Err(invalid("A repository URL can't start with \"-\"."));
    }
    if url.chars().any(|c| c.is_control()) {
        return Err(invalid("The URL has characters git can't take."));
    }
    let head = url.split(['/', '[']).next().unwrap_or(url);
    if head.contains("::") {
        return Err(invalid(
            "That transport runs a command, so it isn't allowed.",
        ));
    }
    if let Some((scheme, rest)) = split_scheme(url) {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "https" | "http" | "ssh" | "git" | "file") {
            return Err(invalid(format!("Perihelion can't clone {scheme}:// URLs.")));
        }
        let authority = rest.split('/').next().unwrap_or("");
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        if scheme != "file" && (host.is_empty() || host.starts_with('-')) {
            return Err(invalid("The URL has no valid host."));
        }
        return Ok(match scheme.as_str() {
            "https" | "http" => web_clone_url(url),
            _ => url.to_owned(),
        });
    }
    if let Some(path) = url.strip_prefix("~/") {
        let home = std::env::var_os("HOME").ok_or_else(|| invalid("No home folder."))?;
        return Ok(PathBuf::from(home)
            .join(path)
            .to_string_lossy()
            .into_owned());
    }
    if Path::new(url).is_absolute() {
        return Ok(url.to_owned());
    }
    match split_scp(url) {
        Some((host, _)) => {
            let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
            if host.starts_with('-') {
                return Err(invalid("The URL has no valid host."));
            }
            Ok(url.to_owned())
        }
        None => Err(invalid(
            "Enter a Git URL, such as https://github.com/owner/repo.",
        )),
    }
}

/// A repository's web page as its clone URL, for the hosts whose page
/// addresses are known; anything else unchanged.
fn web_clone_url(url: &str) -> String {
    let Some((scheme, rest)) = split_scheme(url) else {
        return url.to_owned();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let mut parts: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
    let Some(authority) = parts.first().copied() else {
        return url.to_owned();
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
        .to_ascii_lowercase();
    match host.as_str() {
        "github.com" | "bitbucket.org" => parts.truncate(3),
        "gitlab.com" => {
            if let Some(ix) = parts.iter().position(|part| *part == "-") {
                parts.truncate(ix);
            }
        }
        _ => return url.to_owned(),
    }
    format!("{scheme}://{}", parts.join("/"))
}

/// The folder a clone of `url` goes into by default: its last path segment.
pub fn clone_folder_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let path = path.trim_end_matches('/').trim_end_matches("/.git");
    let name = path.rsplit(['/', ':']).next().unwrap_or("");
    let name = name.trim_end_matches(".git");
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\\' | '/'))
        .collect();
    if matches!(name.as_str(), "" | "." | "..") {
        "repository".to_owned()
    } else {
        name
    }
}

/// The `<host>/<owner>/<repo>` folders ghq clones `url` into; `None` for a
/// local path and anything with a folder that could leave the root.
// shortcut: a percent-encoded path gets the plain folder name; decode it if a
// host needs that.
pub fn clone_repository_path(url: &str) -> Option<String> {
    let (host, path) = match split_scheme(url) {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("file") => return None,
        Some((_, rest)) => {
            let rest = rest.split(['?', '#']).next()?;
            let (authority, path) = rest.split_once('/')?;
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            // The port is no part of the folder's name.
            let host = host.rsplit_once(':').map_or(host, |(host, _)| host);
            (host, path)
        }
        None => {
            let (login, path) = split_scp(url)?;
            (login.rsplit_once('@').map_or(login, |(_, host)| host), path)
        }
    };
    let mut parts = vec![host];
    parts.extend(path.split('/').filter(|part| !part.is_empty()));
    let last = parts.last_mut()?;
    *last = last.strip_suffix(".git").unwrap_or(last);
    let unsafe_part = |part: &&str| {
        matches!(*part, "" | "." | "..")
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || "\\:*?\"<>|%".contains(c))
    };
    (parts.len() >= 2 && !parts.iter().any(unsafe_part)).then(|| parts.join("/"))
}

/// `url` without its login: an http(s) URL loses its user, password and query;
/// any other URL loses only the password.
pub fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = split_scheme(url) else {
        return url.to_owned();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let Some((login, host)) = authority.rsplit_once('@') else {
        let path = match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" => path.split(['?', '#']).next().unwrap_or(path),
            _ => path,
        };
        return format!("{scheme}://{authority}{path}");
    };
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {
            let path = path.split(['?', '#']).next().unwrap_or(path);
            format!("{scheme}://{host}{path}")
        }
        _ => {
            let user = login.split(':').next().unwrap_or("");
            format!("{scheme}://{user}@{host}{path}")
        }
    }
}

/// Git's messages with every URL's login taken out.
pub fn redact_urls(text: &str) -> String {
    let ends = |c: char| c.is_whitespace() || matches!(c, '\'' | '"');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let start = rest[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map_or(0, |ix| {
                ix + rest[ix..].chars().next().map_or(1, char::len_utf8)
            });
        let end = rest[at + 3..]
            .find(ends)
            .map_or(rest.len(), |ix| at + 3 + ix);
        out.push_str(&rest[..start]);
        out.push_str(&without_credentials(&rest[start..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The same repository over the other protocol, `None` when that can't be
/// done safely: a custom port, a login in the URL, or a local path.
pub(crate) fn other_protocol(url: &str) -> Option<String> {
    if let Some((scheme, rest)) = split_scheme(url) {
        let (authority, path) = rest.split_once('/')?;
        match scheme {
            "https" => {
                // Only GitHub's HTTPS refusal is retried over SSH.
                (authority.eq_ignore_ascii_case("github.com") && !path.contains(['?', '#']))
                    .then(|| format!("git@{authority}:{path}"))
            }
            "ssh" => {
                let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
                (!host.contains(':')).then(|| format!("https://{host}/{path}"))
            }
            _ => None,
        }
    } else {
        if Path::new(url).is_absolute() {
            return None;
        }
        let (host, path) = split_scp(url)?;
        let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
        (!path.starts_with('/') && !host.contains('[')).then(|| format!("https://{host}/{path}"))
    }
}

/// Whether git's failure is the kind the other protocol might get past.
fn worth_retrying(url: &str, stderr: &str) -> bool {
    let https = url.starts_with("https://");
    let auth = [
        "Authentication failed",
        "could not read Username",
        "terminal prompts disabled",
    ];
    let ssh = [
        "Permission denied (publickey",
        "Host key verification failed",
    ];
    let signs: &[&str] = if https { &auth } else { &ssh };
    signs.iter().any(|sign| stderr.contains(sign))
}

/// Reads one `git clone --progress` line.
fn parse_progress(line: &str) -> Option<CloneProgress> {
    let line = line.trim();
    let line = line.strip_prefix("remote: ").unwrap_or(line);
    let stage = [
        ("Enumerating objects", CloneStage::Counting),
        ("Counting objects", CloneStage::Counting),
        ("Compressing objects", CloneStage::Counting),
        ("Receiving objects", CloneStage::Receiving),
        ("Resolving deltas", CloneStage::Resolving),
        ("Updating files", CloneStage::CheckingOut),
        ("Filtering content", CloneStage::CheckingOut),
    ]
    .into_iter()
    .find(|(prefix, _)| line.starts_with(prefix))?
    .1;
    let percent = line
        .split_once('%')
        .and_then(|(before, _)| before.rsplit([' ', ':']).next())
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| *n <= 100);
    Some(CloneProgress { stage, percent })
}

/// Clones `url` (as [`parse_clone_url`] returned it) into `destination`, which
/// must not exist or be an empty folder. Returns the URL the clone's `origin`
/// now has.
///
/// The clone is made in a new folder beside `destination` and moved there only
/// when it succeeds, so a failed or cancelled clone removes nothing but what
/// this call made.
///
/// # Errors
/// [`Error::InvalidInput`] when the destination is not empty, when `cancel` was
/// set, and when git fails (its message, without any password).
pub fn clone_repository(
    url: &str,
    destination: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(CloneProgress),
) -> Result<String> {
    check_destination(destination)?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty() && destination.is_absolute())
        .ok_or_else(|| invalid("Choose a full path for the folder."))?;
    std::fs::create_dir_all(parent)?;
    let name = destination
        .file_name()
        .ok_or_else(|| invalid("Choose a folder to clone into."))?
        .to_string_lossy()
        .into_owned();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let staging = parent.join(format!(
        ".{name}.perihelion-clone-{}-{nanos}",
        std::process::id()
    ));
    // Claiming the folder with `create_dir` is what makes it ours to remove.
    std::fs::create_dir(&staging)?;
    let result = clone_with_fallback(url, &staging, cancel, on_progress).and_then(|remote| {
        check_destination(destination)?;
        // Replaces an empty folder; fails if anything appeared in it meanwhile.
        std::fs::rename(&staging, destination)?;
        Ok(remote)
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// Refuses a destination that is a file or a folder with something in it.
fn check_destination(destination: &Path) -> Result<()> {
    match std::fs::read_dir(destination) {
        Ok(mut entries) => match entries.next() {
            None => Ok(()),
            Some(_) => Err(invalid(format!(
                "{} already exists and is not empty.",
                destination.display()
            ))),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(invalid(format!(
            "{} already exists and is not a folder.",
            destination.display()
        ))),
    }
}

fn clone_with_fallback(
    url: &str,
    staging: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(CloneProgress),
) -> Result<String> {
    let mut used = url.to_owned();
    if let Err(first) = run_clone(url, staging, cancel, on_progress) {
        let fallback = other_protocol(url)
            .filter(|_| worth_retrying(url, &first) && !cancel.load(Ordering::Relaxed));
        let Some(fallback) = fallback else {
            return Err(failure(cancel, &first));
        };
        // Git leaves a half-made repository behind when it was killed.
        std::fs::remove_dir_all(staging)?;
        std::fs::create_dir(staging)?;
        if let Err(second) = run_clone(&fallback, staging, cancel, on_progress) {
            return Err(failure(
                cancel,
                &format!("{first}\nTrying the other protocol also failed: {second}"),
            ));
        }
        used = fallback;
    }
    let remote = without_credentials(&used);
    if remote != used {
        // A password in the URL would otherwise stay in `.git/config`.
        Git::new(staging, ["remote", "set-url", "origin"])
            .arg(&remote)
            .run()?;
    }
    Ok(remote)
}

fn failure(cancel: &AtomicBool, stderr: &str) -> Error {
    if cancel.load(Ordering::Relaxed) {
        invalid("The clone was cancelled.")
    } else {
        invalid(redact_urls(stderr))
    }
}

/// Runs one `git clone`. The error is git's message, redacted.
fn run_clone(
    url: &str,
    staging: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(CloneProgress),
) -> std::result::Result<(), String> {
    on_progress(CloneProgress {
        stage: CloneStage::Starting,
        percent: None,
    });
    let mut command = Command::new("git");
    command
        .args(["clone", "--progress", "--"])
        .arg(url)
        .arg(staging)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "file:git:http:https:ssh")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(var);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Error::GitNotFound.to_string(),
        _ => error.to_string(),
    })?;
    let stderr = child.stderr.take().ok_or("git has no output")?;
    let (lines, received) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut line = Vec::new();
        // Progress is redrawn with carriage returns, so split on those too.
        for byte in BufReader::new(stderr).bytes() {
            let Ok(byte) = byte else { break };
            if byte == b'\r' || byte == b'\n' {
                if !line.is_empty() {
                    let _ = lines.send(String::from_utf8_lossy(&line).into_owned());
                    line.clear();
                }
            } else if line.len() < 2048 {
                line.push(byte);
            }
        }
        if !line.is_empty() {
            let _ = lines.send(String::from_utf8_lossy(&line).into_owned());
        }
    });
    let mut messages: Vec<String> = Vec::new();
    let mut last = None;
    let status = loop {
        match received.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => match parse_progress(&line) {
                Some(progress) if last != Some(progress) => {
                    last = Some(progress);
                    on_progress(progress);
                }
                Some(_) => {}
                None => {
                    messages.push(line);
                    let extra = messages.len().saturating_sub(8);
                    messages.drain(..extra);
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break child.wait().map_err(|e| e.to_string())?;
            }
        }
        if cancel.load(Ordering::Relaxed) {
            kill_group(&mut child);
            return Err("The clone was cancelled.".to_owned());
        }
    };
    if status.success() {
        Ok(())
    } else {
        messages.retain(|line| !line.starts_with("Cloning into"));
        Err(redact_urls(&messages.join("\n")))
    }
}

/// Stops git and the helpers it started, such as `ssh` and `index-pack`.
fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-9", "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        Git::new(dir, args.iter().copied())
            .config("user.name=Perihelion")
            .config("user.email=perihelion@example.invalid")
            .config("commit.gpgsign=false")
            .run()
            .unwrap();
    }

    /// A bare repository with one commit, and the folder that holds it.
    fn origin() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("README.md"), "hello\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "first"]);
        git(dir.path(), &["clone", "-q", "--bare", "work", "origin.git"]);
        let url = dir.path().join("origin.git").to_string_lossy().into_owned();
        (dir, url)
    }

    fn clone(url: &str, destination: &Path) -> Result<String> {
        clone_repository(url, destination, &AtomicBool::new(false), &mut |_| {})
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn urls_that_run_commands_or_look_like_options_are_refused() {
        for url in [
            "",
            "-oProxyCommand=x",
            "--upload-pack=touch /tmp/x",
            "ext::sh -c touch% /tmp/x",
            "fd::17",
            "ssh://-oProxyCommand=x/repo",
            "-host:repo",
            "git@-host:repo",
            "ftp://host/repo",
            "relative/path",
            "https://",
            "https://host/re\npo",
        ] {
            assert!(parse_clone_url(url).is_err(), "{url:?}");
        }
    }

    #[test]
    fn accepted_urls_and_web_pages() {
        for (typed, url) in [
            (" https://github.com/o/r ", "https://github.com/o/r"),
            (
                "https://github.com/o/r/tree/main/src?tab=1",
                "https://github.com/o/r",
            ),
            (
                "https://gitlab.com/g/sub/r/-/merge_requests/3",
                "https://gitlab.com/g/sub/r",
            ),
            ("git@github.com:o/r.git", "git@github.com:o/r.git"),
            ("ssh://git@host:22/o/r", "ssh://git@host:22/o/r"),
            ("git clone https://host/o/r", "https://host/o/r"),
            ("/srv/repo.git", "/srv/repo.git"),
        ] {
            assert_eq!(parse_clone_url(typed).unwrap(), url, "{typed}");
        }
        assert_eq!(clone_folder_name("git@github.com:o/harbor.git"), "harbor");
        assert_eq!(clone_folder_name("https://host/o/r/"), "r");
        assert_eq!(clone_folder_name("https://host/.."), "repository");
        for (url, path) in [
            ("git@github.com:o/harbor.git", Some("github.com/o/harbor")),
            ("ssh://git@host:2222/g/sub/r/", Some("host/g/sub/r")),
            ("https://me:pw@host/o/r.git?x=1", Some("host/o/r")),
            ("https://host/o/../r", None),
            ("https://host/o/%2e%2e", None),
            ("/srv/repo", None),
            ("file:///srv/repo", None),
        ] {
            assert_eq!(clone_repository_path(url).as_deref(), path, "{url}");
        }
    }

    #[test]
    fn credentials_never_reach_a_message() {
        assert_eq!(
            without_credentials("https://me:s3cret@host/o/r?token=s3cret"),
            "https://host/o/r"
        );
        assert_eq!(
            without_credentials("https://s3cret@host/o/r"),
            "https://host/o/r"
        );
        assert_eq!(
            without_credentials("ssh://git:s3cret@host/o/r"),
            "ssh://git@host/o/r"
        );
        let said = redact_urls("fatal: unable to access 'https://me:s3cret@host/o/r/': 403");
        assert_eq!(said, "fatal: unable to access 'https://host/o/r/': 403");
    }

    #[test]
    fn the_fallback_keeps_to_urls_it_can_rewrite() {
        assert_eq!(
            other_protocol("git@host:o/r.git").as_deref(),
            Some("https://host/o/r.git")
        );
        assert_eq!(
            other_protocol("https://github.com/o/r").as_deref(),
            Some("git@github.com:o/r")
        );
        assert_eq!(
            other_protocol("ssh://git@host/o/r").as_deref(),
            Some("https://host/o/r")
        );
        assert_eq!(other_protocol("https://me@github.com/o/r"), None);
        assert_eq!(other_protocol("https://host/o/r"), None);
        assert_eq!(other_protocol("ssh://git@host:2222/o/r"), None);
        assert_eq!(other_protocol("/srv/repo.git"), None);
        assert!(worth_retrying(
            "git@host:o/r",
            "git@host: Permission denied (publickey)."
        ));
        assert!(!worth_retrying(
            "git@host:o/r",
            "fatal: repository not found"
        ));
    }

    #[test]
    fn progress_lines_are_read() {
        assert_eq!(
            parse_progress("Receiving objects:  45% (9/20), 1.00 MiB"),
            Some(CloneProgress {
                stage: CloneStage::Receiving,
                percent: Some(45)
            })
        );
        assert_eq!(
            parse_progress("remote: Counting objects: 100% (3/3), done.").and_then(|p| p.percent),
            Some(100)
        );
        assert_eq!(parse_progress("fatal: nope"), None);
    }

    #[test]
    fn clones_into_a_new_or_empty_folder_only() {
        let (_origin, url) = origin();
        let to = tempfile::tempdir().unwrap();
        let fresh = to.path().join("fresh");
        assert_eq!(clone(&url, &fresh).unwrap(), url);
        assert!(fresh.join("README.md").is_file());

        let empty = to.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        clone(&url, &empty).unwrap();
        assert!(empty.join("README.md").is_file());

        let full = to.path().join("full");
        std::fs::create_dir(&full).unwrap();
        std::fs::write(full.join("mine.txt"), "mine").unwrap();
        let error = clone(&url, &full).unwrap_err().to_string();
        assert!(error.contains("not empty"), "{error}");
        assert_eq!(entries(&full), ["mine.txt"]);
        assert_eq!(entries(to.path()), ["empty", "fresh", "full"]);
    }

    #[test]
    fn a_failed_or_cancelled_clone_removes_only_what_it_made() {
        let (_origin, url) = origin();
        let to = tempfile::tempdir().unwrap();
        let kept = to.path().join("kept");
        std::fs::create_dir(&kept).unwrap();
        assert!(clone("/nowhere/at/all.git", &kept).is_err());
        assert!(clone("/nowhere/at/all.git", &to.path().join("new")).is_err());
        let cancelled = clone_repository(
            &url,
            &to.path().join("stopped"),
            &AtomicBool::new(true),
            &mut |_| {},
        );
        assert!(cancelled.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(entries(to.path()), ["kept"]);
    }
}

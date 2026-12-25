//! What a new worktree gets besides a plain checkout: sparse patterns, a
//! copy-on-write seed and its submodules.

use std::collections::HashSet;
use std::path::Path;

use crate::error::Result;
use crate::git::{Git, LONG_TIMEOUT};
use crate::repo::{Repo, Worktree, branch_exists};

/// How a new worktree gets its files.
#[derive(Clone, Copy, Debug, Default)]
pub struct Checkout<'a> {
    /// Non-cone sparse-checkout patterns: only what they match is written.
    pub sparse: Option<&'a str>,
    /// Clone unchanged files from the main checkout copy-on-write (APFS).
    pub fast: bool,
}

/// Committed files above this size are not read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The text of the regular file `path` as committed in `rev`; `None` when
/// there is none, when it is over 1 MiB, or when it is a link or a folder. Nothing outside the
/// repository can be named: git looks only in the commit's tree.
pub fn committed_file(dir: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    let parts: Vec<&str> = path.split('/').filter(|part| *part != ".").collect();
    if rev.starts_with('-') || parts.iter().any(|part| part.is_empty() || *part == "..") {
        return Ok(None);
    }
    let path = parts.join("/");
    let entry = Git::new(dir, ["ls-tree", "-l", "-z", rev, "--", &path])
        .run()?
        .stdout;
    let entry = String::from_utf8_lossy(&entry);
    // `<mode> blob <oid> <size>\t<path>`.
    let size = entry
        .split_once('\t')
        .and_then(|(info, _)| info.split_whitespace().nth(3)?.parse::<u64>().ok());
    if !entry.starts_with("100") || size.is_none_or(|size| size > MAX_FILE_BYTES) {
        return Ok(None);
    }
    let blob = format!("{rev}:{path}");
    let out = Git::new(dir, ["cat-file", "blob", &blob]).run()?;
    Ok(Some(out.raw_text()))
}

impl Repo {
    /// [`Repo::create_worktree`] with `how`. When it fails after the folder was
    /// made, the folder and a branch made for it are taken away again.
    ///
    /// # Errors
    /// As [`Repo::create_worktree`], and when git refuses the patterns or the
    /// checkout.
    pub fn create_worktree_with(
        &self,
        dir: &Path,
        branch: &str,
        base_ref: Option<&str>,
        how: Checkout<'_>,
    ) -> Result<Worktree> {
        let rev = if branch_exists(self.root(), branch)? {
            branch
        } else {
            base_ref.unwrap_or("HEAD")
        };
        // A sparse checkout writes little, and its files are git's to choose.
        let fast = how.fast && how.sparse.is_none() && can_clone(self.root(), rev)?;
        if how.sparse.is_none() && !fast {
            return self.create_worktree(dir, branch, base_ref);
        }
        let made_branch = rev != branch;
        let worktree = self.add_worktree(dir, branch, base_ref, false)?;
        let filled = match how.sparse {
            Some(patterns) => sparse_checkout(&worktree.path, patterns),
            None => clone_checkout(self.root(), &worktree.path),
        };
        if let Err(error) = filled {
            // Forced: a folder made just now, with its files not written yet.
            if let Err(error) = self.remove_worktree(&worktree.path, true) {
                log::warn!("couldn't remove {}: {error}", worktree.path.display());
            } else if made_branch {
                let _ = Git::new(self.root(), ["branch", "-D", "--", branch]).run();
            }
            return Err(error);
        }
        Ok(worktree)
    }
}

fn sparse_checkout(dir: &Path, patterns: &str) -> Result<()> {
    Git::new(dir, ["sparse-checkout", "set", "--no-cone", "--stdin"])
        .stdin(patterns.as_bytes().to_vec())
        .timeout(LONG_TIMEOUT)
        .run()?;
    Git::new(dir, ["checkout", "--quiet"])
        .timeout(LONG_TIMEOUT)
        .run()?;
    Ok(())
}

/// The hooks the configuration names, which newer versions of git run.
fn config_hooks(root: &Path) -> Result<String> {
    Ok(Git::new(root, ["config", "--get-regexp", r"^hook\."])
        .allow_exit(1)
        .run()?
        .text())
}

/// Whether a file the main checkout has unchanged holds byte for byte what a
/// checkout of `rev` writes, and skipping git's writing of it changes nothing
/// else. In doubt: no.
fn can_clone(root: &Path, rev: &str) -> Result<bool> {
    if !cfg!(target_os = "macos") || rev.starts_with('-') {
        return Ok(false);
    }
    let config = |key: &str| -> Result<String> {
        Ok(Git::new(root, ["config", "--get", key])
            .allow_exit(1)
            .run()?
            .text()
            .to_lowercase())
    };
    // Both let a file on disk differ from what is stored while git calls it
    // unchanged.
    if !matches!(config("core.autocrlf")?.as_str(), "" | "false") || !config("core.eol")?.is_empty()
    {
        return Ok(false);
    }
    // A checkout runs this hook; one that writes no files would not.
    let hook = Git::new(root, ["rev-parse", "--git-path", "hooks/post-checkout"])
        .run()?
        .text();
    if root.join(hook).exists() || !config_hooks(root)?.is_empty() {
        return Ok(false);
    }
    let files = Git::new(root, ["ls-tree", "-r", "-z", "--name-only", rev])
        .run()?
        .stdout;
    if files.is_empty() {
        return Ok(false);
    }
    // Attributes that make a checkout write something else than is stored, as
    // `rev` has them: the main checkout may be on another commit. The user's and
    // the repository's own attribute files count too.
    let source = format!("--source={rev}");
    let attrs = Git::new(
        root,
        [
            "check-attr",
            &source,
            "--stdin",
            "-z",
            "filter",
            "text",
            "crlf",
            "eol",
            "ident",
            "working-tree-encoding",
        ],
    )
    .stdin(files)
    .run();
    // A git too old for `--source` cannot tell.
    let Ok(attrs) = attrs else {
        return Ok(false);
    };
    Ok(attrs
        .stdout
        .split(|byte| *byte == 0)
        .skip(2)
        .step_by(3)
        .all(|value| matches!(value, b"unspecified" | b"unset" | b"")))
}

/// The permissions git gives a new file with `bits` here: the umask applies.
#[cfg(unix)]
fn created_mode(dir: &Path) -> Result<u32> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let probe = dir.join(".perihelion-umask");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o777)
        .open(&probe)?;
    let mode = file.metadata()?.permissions().mode() & 0o777;
    std::fs::remove_file(&probe)?;
    Ok(mode)
}

/// Fills the empty worktree at `dir`: files the main checkout has unchanged are
/// cloned, and git writes whatever is missing or differs. Only tracked files
/// are looked at, so nothing ignored or untracked comes along.
fn clone_checkout(root: &Path, dir: &Path) -> Result<()> {
    let list = |dir: &Path, args: &[&str]| -> Result<Vec<String>> {
        let out = Git::new(dir, args).timeout(LONG_TIMEOUT).run()?.stdout;
        Ok(out
            .split(|byte| *byte == 0)
            .filter_map(|entry| std::str::from_utf8(entry).ok())
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect())
    };
    let changed: HashSet<String> = list(root, &["diff-files", "--name-only", "-z"])?
        .into_iter()
        .collect();
    // `<mode> <oid> 0\t<path>` in the index, `<mode> blob <oid>\t<path>` in a tree.
    let wanted: HashSet<(String, String, String)> = list(dir, &["ls-tree", "-r", "-z", "HEAD"])?
        .iter()
        .filter_map(|entry| {
            let (info, path) = entry.split_once('\t')?;
            let mut info = info.split(' ');
            let (mode, _, oid) = (info.next()?, info.next()?, info.next()?);
            Some((mode.to_owned(), oid.to_owned(), path.to_owned()))
        })
        .collect();
    let root = root.canonicalize()?;
    #[cfg(unix)]
    let allowed = created_mode(dir)?;
    for entry in list(&root, &["ls-files", "-s", "-z"])? {
        let Some((info, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut info = info.split(' ');
        let (Some(mode), Some(oid), Some("0")) = (info.next(), info.next(), info.next()) else {
            continue;
        };
        let key = (mode.to_owned(), oid.to_owned(), path.to_owned());
        if !mode.starts_with("100") || !wanted.contains(&key) || changed.contains(path) {
            continue;
        }
        let source = root.join(path);
        // A link anywhere on the way would read from somewhere else.
        if source.canonicalize().ok().as_ref() != Some(&source) {
            continue;
        }
        // A clone would be locked like its source, and git could not replace it.
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt;
            /// `UF_IMMUTABLE`, `UF_APPEND`, `SF_IMMUTABLE` and `SF_APPEND`.
            const LOCKED: u32 = 0x0006_0006;
            if source.metadata()?.st_flags() & LOCKED != 0 {
                continue;
            }
        }
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // `clonefile` on APFS. A file that fails is written by git below.
        if std::fs::copy(&source, &target).is_err() {
            continue;
        }
        // The copy has the source's permissions; a checkout would not.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bits = if mode == "100755" { 0o777 } else { 0o666 };
            let permissions = std::fs::Permissions::from_mode(bits & allowed);
            if std::fs::set_permissions(&target, permissions).is_err() {
                // Not there: git writes it below.
                std::fs::remove_file(&target)?;
            }
        }
    }
    Git::new(dir, ["read-tree", "HEAD"])
        .timeout(LONG_TIMEOUT)
        .run()?;
    // Git hashes each clone; only what differs is written again.
    Git::new(dir, ["update-index", "-q", "--refresh"])
        .allow_exit(1)
        .timeout(LONG_TIMEOUT)
        .run()?;
    Git::new(dir, ["reset", "--hard", "--quiet"])
        .timeout(LONG_TIMEOUT)
        .run()?;
    Ok(())
}

/// Checks out the submodules of the worktree at `dir`, nested ones too with
/// `recursive`. Nothing happens in a repository without any.
///
/// # Errors
/// When one cannot be cloned or checked out; the others may be there.
pub fn init_submodules(dir: &Path, recursive: bool) -> Result<()> {
    // Asked of the commit: sparse patterns can leave the file out.
    if committed_file(dir, "HEAD", ".gitmodules")?.is_none() {
        return Ok(());
    }
    // A cleanup asks the reflog whether a commit was left behind.
    let mut git = Git::new(dir, ["submodule", "update", "--init", "--checkout"])
        .config("core.logAllRefUpdates=true");
    if recursive {
        git = git.arg("--recursive");
    }
    #[cfg(test)]
    {
        git = git.config("protocol.file.allow=always");
    }
    git.timeout(LONG_TIMEOUT).run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn git(dir: &Path, args: &[&str]) -> String {
        Git::new(dir, args)
            .config("user.name=t")
            .config("user.email=t@example.com")
            .config("protocol.file.allow=always")
            .run()
            .unwrap()
            .text()
    }

    fn repo(dir: &Path, files: &[(&str, &str)]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "init"]);
        dir.to_path_buf()
    }

    fn status(dir: &Path) -> String {
        git(dir, &["status", "--porcelain", "--untracked-files=all"])
    }

    #[test]
    fn a_committed_file_is_read_and_nothing_else() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(&tmp.path().join("r"), &[(".t3/sparse", "/src/\n")]);
        std::os::unix::fs::symlink("/etc/hosts", root.join("link")).unwrap();
        git(&root, &["add", "link"]);
        git(&root, &["commit", "-q", "-m", "link"]);
        let read = |path| committed_file(&root, "HEAD", path).unwrap();
        assert_eq!(read("./.t3/sparse"), Some("/src/\n".to_owned()));
        for path in ["link", ".t3", "../r/.t3/sparse", "/etc/hosts", "missing"] {
            assert_eq!(read(path), None, "{path}");
        }
        std::fs::write(root.join("big"), vec![b'a'; MAX_FILE_BYTES as usize + 1]).unwrap();
        git(&root, &["add", "big"]);
        git(&root, &["commit", "-q", "-m", "big"]);
        assert_eq!(read("big"), None);
    }

    #[test]
    fn sparse_patterns_leave_the_rest_out() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(&tmp.path().join("r"), &[("src/a", "a"), ("docs/b", "b")]);
        let repo = Repo::discover(&root).unwrap();
        let dir = tmp.path().join("wt");
        let how = Checkout {
            sparse: Some("/src/\n"),
            fast: true,
        };
        repo.create_worktree_with(&dir, "side", None, how).unwrap();
        assert!(dir.join("src/a").exists());
        assert!(!dir.join("docs/b").exists());
        assert_eq!(status(&dir), "");
        assert!(crate::is_removable(&dir).unwrap());
        // The main checkout keeps everything.
        assert!(root.join("docs/b").exists());
    }

    #[test]
    fn a_fast_checkout_holds_the_commit_and_nothing_local() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(
            &tmp.path().join("r"),
            &[
                (".gitignore", ".env\n"),
                ("a", "a"),
                ("d/b", "b"),
                ("c", "c"),
            ],
        );
        std::fs::write(root.join(".env"), "secret").unwrap();
        std::fs::write(root.join("untracked"), "u").unwrap();
        std::fs::write(root.join("a"), "edited").unwrap();
        std::fs::remove_file(root.join("c")).unwrap();
        let repo = Repo::discover(&root).unwrap();
        let dir = tmp.path().join("wt");
        let how = Checkout {
            sparse: None,
            fast: true,
        };
        repo.create_worktree_with(&dir, "side", None, how).unwrap();
        let read = |path| std::fs::read_to_string(dir.join(path)).unwrap();
        assert_eq!(
            (read("a"), read("d/b"), read("c")),
            ("a".into(), "b".into(), "c".into())
        );
        assert!(!dir.join(".env").exists() && !dir.join("untracked").exists());
        assert_eq!(status(&dir), "");
        // Writing in the clone leaves the source alone.
        std::fs::write(dir.join("d/b"), "new").unwrap();
        assert_eq!(std::fs::read_to_string(root.join("d/b")).unwrap(), "b");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_fast_checkout_writes_what_a_normal_one_writes() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        // Each case leaves the main checkout with other bytes or permissions
        // than a checkout of `base` writes, while git calls it unchanged.
        type Case = (&'static str, fn(&Path), &'static str);
        let crlf = |root: &Path| {
            std::fs::write(root.join("a"), "one\r\n").unwrap();
            git(root, &["add", "a"]);
        };
        let cases: [Case; 5] = [
            (
                "auto",
                |root| {
                    std::fs::write(root.join(".git/info/attributes"), "* text=auto\n").unwrap();
                },
                "HEAD",
            ),
            (
                "autocrlf",
                |root| {
                    git(root, &["config", "core.autocrlf", "input"]);
                },
                "HEAD",
            ),
            (
                "behind",
                |root| {
                    git(root, &["checkout", "-q", "-b", "next"]);
                    std::fs::write(root.join(".gitattributes"), "a text eol=crlf\n").unwrap();
                    git(root, &["add", "-A"]);
                    git(root, &["commit", "-q", "-m", "crlf"]);
                    git(root, &["checkout", "-q", "main"]);
                },
                "next",
            ),
            (
                "info",
                |root| {
                    std::fs::write(root.join(".git/info/attributes"), "a eol=crlf\n").unwrap();
                },
                "HEAD",
            ),
            (
                "mode",
                |root| {
                    let only_me = std::fs::Permissions::from_mode(0o600);
                    std::fs::set_permissions(root.join("a"), only_me).unwrap();
                },
                "HEAD",
            ),
        ];
        for (name, set_up, base) in cases {
            let root = repo(&tmp.path().join(name), &[("a", "one\n")]);
            set_up(&root);
            if matches!(name, "auto" | "autocrlf") {
                crlf(&root);
            }
            let repo = Repo::discover(&root).unwrap();
            let fast = tmp.path().join(format!("{name}-fast"));
            let plain = tmp.path().join(format!("{name}-plain"));
            let how = Checkout {
                sparse: None,
                fast: true,
            };
            repo.create_worktree_with(&fast, "fast", Some(base), how)
                .unwrap();
            repo.create_worktree(&plain, "plain", Some(base)).unwrap();
            let file = |dir: &Path| {
                let path = dir.join("a");
                let mode = std::fs::metadata(&path).unwrap().permissions().mode();
                (std::fs::read(&path).unwrap(), mode)
            };
            assert_eq!(file(&fast), file(&plain), "{name}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_locked_file_or_a_configured_hook_leaves_the_checkout_to_git() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(&tmp.path().join("r"), &[("a", "one\n"), ("b", "two\n")]);
        let flags = |flag: &str| {
            let done = std::process::Command::new("/usr/bin/chflags")
                .args([flag, root.join("a").to_str().unwrap()])
                .status();
            assert!(done.unwrap().success());
        };
        flags("uchg");
        let dir = tmp.path().join("fast");
        let how = Checkout {
            sparse: None,
            fast: true,
        };
        let repo = Repo::discover(&root).unwrap();
        let made = repo.create_worktree_with(&dir, "fast", None, how);
        flags("nouchg");
        made.unwrap();
        std::fs::write(dir.join("a"), "changed").unwrap();
        assert_eq!(std::fs::read(dir.join("b")).unwrap(), b"two\n");

        assert!(can_clone(&root, "HEAD").unwrap());
        git(&root, &["config", "hook.build.event", "post-checkout"]);
        assert!(!can_clone(&root, "HEAD").unwrap());
    }

    #[test]
    fn a_local_branch_is_found_by_its_full_name_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(&tmp.path().join("r"), &[("a", "a")]);
        git(&root, &["branch", "topic/one"]);
        git(&root, &["tag", "v1"]);
        let exists = |name| crate::branch_exists(&root, name).unwrap();
        assert!(exists("main") && exists("topic/one"));
        assert!(!exists("topic") && !exists("v1") && !exists("gone"));
    }

    #[test]
    fn submodules_come_along_as_deep_as_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let leaf = repo(&tmp.path().join("leaf"), &[("l", "l")]);
        let mid = repo(&tmp.path().join("mid"), &[("m", "m")]);
        let add = |into: &Path, from: &Path, name: &str| {
            git(
                into,
                &["submodule", "add", "-q", from.to_str().unwrap(), name],
            );
            git(into, &["commit", "-q", "-m", name]);
        };
        add(&mid, &leaf, "leaf");
        let root = repo(&tmp.path().join("r"), &[("a", "a")]);
        add(&root, &mid, "mid");
        let repo = Repo::discover(&root).unwrap();
        for (recursive, name) in [(false, "top"), (true, "all")] {
            let dir = tmp.path().join(name);
            repo.create_worktree(&dir, name, None).unwrap();
            init_submodules(&dir, recursive).unwrap();
            assert!(dir.join("mid/m").exists());
            assert_eq!(dir.join("mid/leaf/l").exists(), recursive);
        }
    }
}

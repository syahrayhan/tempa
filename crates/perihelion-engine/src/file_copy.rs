//! Copies a file onto a path the user picked.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// Copies the content of `source` to `target`, or to the file a link there points to. The
/// copy is built beside it and renamed over it, so a failed copy leaves the old file whole.
/// A replaced file keeps its rights, and a read-only one is refused. Refused too when both
/// name one file, through a link or with another case.
pub fn copy_file_over(source: &Path, target: &Path) -> io::Result<()> {
    if same_file(source, target)? {
        return Err(io::Error::other(
            "That is the file itself. Choose another name or folder.",
        ));
    }
    let target = &pointed_at(target)?;
    let rights = match fs::metadata(target) {
        Ok(old) if old.permissions().readonly() => {
            return Err(io::Error::other("That file is read-only."));
        }
        Ok(old) => old.permissions(),
        Err(_) => fs::metadata(source)?.permissions(),
    };
    let mut from = File::open(source)?;
    let folder = target.parent().unwrap_or(Path::new(""));
    let copy = folder.join(format!(
        ".perihelion-copy-{}-{}",
        std::process::id(),
        perihelion_core::now_ms()
    ));
    let mut options = OpenOptions::new();
    // Claims the name, so that a file or link already there is never written through.
    options.write(true).create_new(true);
    // Nobody else reads it before it has the rights it is meant to have.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut to = options.open(&copy)?;
    let copied = io::copy(&mut from, &mut to)
        .and_then(|_| to.set_permissions(rights))
        .and_then(|()| {
            drop(to);
            fs::rename(&copy, target)
        });
    if copied.is_err() {
        let _ = fs::remove_file(&copy);
    }
    copied
}

/// The file a chain of links ends at, whether it exists or not.
fn pointed_at(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    // As many links as the system itself follows.
    for _ in 0..40 {
        let Ok(next) = fs::read_link(&path) else {
            return Ok(path);
        };
        path = path.parent().unwrap_or(Path::new("")).join(next);
    }
    Err(io::Error::other("Too many links."))
}

fn same_file(source: &Path, target: &Path) -> io::Result<bool> {
    let Ok(_target) = std::fs::metadata(target) else {
        return Ok(false);
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let source = std::fs::metadata(source)?;
        Ok((source.dev(), source.ino()) == (_target.dev(), _target.ino()))
    }
    #[cfg(not(unix))]
    {
        Ok(source.canonicalize()? == target.canonicalize()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_never_copied_onto_itself() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "keep me").unwrap();
        std::fs::hard_link(&file, dir.path().join("hard.txt")).unwrap();
        let mut same = vec![file.clone(), dir.path().join("hard.txt")];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, dir.path().join("link.txt")).unwrap();
            same.push(dir.path().join("link.txt"));
        }
        // Only where the disk ignores case.
        if dir.path().join("A.TXT").exists() {
            same.push(dir.path().join("A.TXT"));
        }
        for target in same {
            assert!(copy_file_over(&file, &target).is_err(), "{target:?}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me");
        }
        let other = dir.path().join("b.txt");
        std::fs::write(&other, "old").unwrap();
        copy_file_over(&file, &other).unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep me");
        assert!(copy_file_over(&dir.path().join("gone"), &other).is_err());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep me");
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_rights_and_a_link_is_written_through() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let mode = |name: &str| std::fs::metadata(at(name)).unwrap().permissions().mode() & 0o777;
        let set = |name: &str, mode: u32| {
            std::fs::set_permissions(at(name), std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let read = |name: &str| std::fs::read_to_string(at(name)).unwrap();
        std::fs::write(at("source"), "new").unwrap();
        set("source", 0o644);
        std::fs::write(at("private"), "old").unwrap();
        set("private", 0o600);
        copy_file_over(&at("source"), &at("private")).unwrap();
        assert_eq!((read("private").as_str(), mode("private")), ("new", 0o600));
        // A new file takes the source's rights.
        copy_file_over(&at("source"), &at("fresh")).unwrap();
        assert_eq!(mode("fresh"), 0o644);

        std::fs::write(at("locked"), "old").unwrap();
        set("locked", 0o444);
        assert!(copy_file_over(&at("source"), &at("locked")).is_err());
        assert_eq!((read("locked").as_str(), mode("locked")), ("old", 0o444));

        std::fs::write(at("pointed"), "old").unwrap();
        std::os::unix::fs::symlink("pointed", at("link")).unwrap();
        std::os::unix::fs::symlink("missing", at("dangling")).unwrap();
        for (link, file) in [("link", "pointed"), ("dangling", "missing")] {
            copy_file_over(&at("source"), &at(link)).unwrap();
            assert!(at(link).symlink_metadata().unwrap().is_symlink(), "{link}");
            assert_eq!(read(file), "new");
        }
        // A copy that fails leaves nothing behind.
        std::fs::create_dir(at("folder")).unwrap();
        assert!(copy_file_over(&at("folder"), &at("other")).is_err());
        assert!(!at("other").exists());
        assert!(no_temporary_copy(dir.path()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_locked_source_is_copied_without_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::write(&source, "new").unwrap();
        let flags = |flag: &str| {
            let status = std::process::Command::new("/usr/bin/chflags")
                .arg(flag)
                .arg(&source)
                .status();
            assert!(status.unwrap().success());
        };
        flags("uchg");
        let copied = copy_file_over(&source, &dir.path().join("copy"));
        flags("nouchg");
        copied.unwrap();
        assert!(no_temporary_copy(dir.path()));
        std::fs::write(dir.path().join("copy"), "writable").unwrap();
    }

    fn no_temporary_copy(folder: &Path) -> bool {
        std::fs::read_dir(folder).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".perihelion-copy-")
        })
    }
}

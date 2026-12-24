//! Copies a file onto a path the user picked.

use std::io;
use std::path::Path;

/// Copies `source` to `target`, replacing what is there. The copy is built beside `target`
/// and renamed over it, so a failed copy leaves the old file whole. Refused when both name
/// one file, through a link or with another case too.
pub fn copy_file_over(source: &Path, target: &Path) -> io::Result<()> {
    if same_file(source, target)? {
        return Err(io::Error::other(
            "That is the file itself. Choose another name or folder.",
        ));
    }
    let folder = target.parent().unwrap_or(Path::new(""));
    let copy = folder.join(format!(
        ".tempa-copy-{}-{}",
        std::process::id(),
        tempa_core::now_ms()
    ));
    // Claims the name, so that a file or link already there is never written through.
    std::fs::File::create_new(&copy)?;
    let copied = std::fs::copy(source, &copy).and_then(|_| std::fs::rename(&copy, target));
    if copied.is_err() {
        let _ = std::fs::remove_file(&copy);
    }
    copied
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
}

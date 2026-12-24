//! A document is relative to the checkout it was opened from, never the currently visible one.
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;

const MAX_EDIT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct FileKey {
    pub root: PathBuf,
    pub path: String,
}

#[derive(Clone)]
pub(crate) struct Document {
    pub key: FileKey,
    #[cfg(unix)]
    root: Arc<File>,
}

impl FileKey {
    pub fn read(self) -> Result<(Document, String), String> {
        let path = Path::new(&self.path);
        if path.as_os_str().is_empty()
            || !path
                .components()
                .all(|p| matches!(p, Component::Normal(s) if !s.eq_ignore_ascii_case(".git")))
        {
            return Err("Not a regular worktree path.".into());
        }
        #[cfg(unix)]
        let root = Arc::new(File::open(&self.root).map_err(|e| e.to_string())?);
        let doc = Document {
            key: self,
            #[cfg(unix)]
            root,
        };
        let mut file = doc.file(false)?;
        let text = read_text(&mut file, &doc.key.path)?;
        Ok((doc, text))
    }
}

impl Document {
    pub fn changed_message(&self) -> String {
        format!("{} changed on disk while you were editing.", self.key.path)
    }

    fn file(&self, write: bool) -> Result<File, String> {
        let path = Path::new(&self.key.path);
        #[cfg(unix)]
        let file: File = {
            use rustix::fs::{Mode, OFlags, openat};
            // Walk from the original directory handle. Never follow a substituted symlink,
            // including one in a parent directory, and never truncate before checking bytes.
            let mut dir = self.root.try_clone().map_err(|e| e.to_string())?;
            let mut parts = path.components().peekable();
            loop {
                let name = parts.next().ok_or("Missing file name")?.as_os_str();
                let flags = OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
                let mode = if parts.peek().is_some() {
                    OFlags::RDONLY | OFlags::DIRECTORY
                } else if write {
                    OFlags::RDWR
                } else {
                    OFlags::RDONLY
                };
                let fd = openat(&dir, name, flags | mode, Mode::empty())
                    .map_err(|e| format!("Couldn't open {}: {e}", self.key.path))?;
                if parts.peek().is_none() {
                    break fd.into();
                }
                dir = fd.into();
            }
        };
        #[cfg(not(unix))]
        let file = {
            let root = self.key.root.canonicalize().map_err(|e| e.to_string())?;
            let target = root.join(path);
            if target.canonicalize().map_err(|e| e.to_string())? != target {
                return Err("Linked files cannot be edited here.".into());
            }
            File::options()
                .read(true)
                .write(write)
                .open(target)
                .map_err(|e| e.to_string())?
        };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("Not a regular file.".into());
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) > 1 {
            return Err("Hard-linked files cannot be edited here.".into());
        }
        Ok(file)
    }

    /// Writes `text` only while the file still holds `expected`.
    pub fn write(&self, expected: &str, text: &str) -> Result<(), String> {
        self.replace(&[expected], text)
    }

    /// What the file holds now.
    pub fn text(&self) -> Result<String, String> {
        read_text(&mut self.file(false)?, &self.key.path)
    }

    /// Writes `text` only while the file holds one of `expected`.
    pub fn replace(&self, expected: &[&str], text: &str) -> Result<(), String> {
        if text.len() > MAX_EDIT_BYTES {
            return Err("The edited file exceeds the 2 MiB limit.".into());
        }
        // Review and Files may each hold a buffer on this file. Serialize their
        // byte check and write so two simultaneous local saves cannot both win.
        static SAVES: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _save = SAVES.lock().unwrap_or_else(|error| error.into_inner());
        let mut file = self.file(true)?;
        let current = read_text(&mut file, &self.key.path)?;
        if !expected.contains(&current.as_str()) {
            return Err(self.changed_message());
        }
        file.rewind()
            .and_then(|_| file.write_all(text.as_bytes()))
            .and_then(|_| file.set_len(text.len() as u64))
            .map_err(|e| format!("Couldn't save {}: {e}", self.key.path))
    }
}

fn read_text(file: &mut File, path: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    file.take(MAX_EDIT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_EDIT_BYTES {
        return Err(format!("{path} is too large to edit here (2 MiB limit)."));
    }
    if bytes.contains(&0) {
        return Err(format!("{path} is a binary file."));
    }
    String::from_utf8(bytes).map_err(|_| format!("{path} isn't UTF-8 text."))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(root: &Path, path: &str) -> FileKey {
        FileKey {
            root: root.into(),
            path: path.into(),
        }
    }
    #[test]
    fn save_is_scoped_to_the_opened_worktree_and_original_bytes() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for dir in [&a, &b] {
            std::fs::write(dir.path().join("f"), "same\r\n").unwrap();
        }
        let (doc, original) = key(a.path(), "f").read().unwrap();
        doc.write(&original, "new").unwrap();
        assert_eq!(std::fs::read(a.path().join("f")).unwrap(), b"new");
        assert_eq!(std::fs::read(b.path().join("f")).unwrap(), b"same\r\n");
        std::fs::write(a.path().join("f"), "external").unwrap();
        assert!(
            doc.write("new", "stale")
                .unwrap_err()
                .contains("changed on disk")
        );
        assert_eq!(std::fs::read(a.path().join("f")).unwrap(), b"external");
    }
    #[test]
    fn only_one_concurrent_save_can_replace_the_same_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "old").unwrap();
        let (doc, expected) = key(dir.path(), "f").read().unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|t| {
            let first = t.spawn(|| {
                start.wait();
                doc.write(&expected, "first")
            });
            start.wait();
            let second = doc.write(&expected, "second");
            assert_ne!(first.join().unwrap().is_ok(), second.is_ok());
        });
    }

    #[test]
    fn rejects_nontext_oversized_and_non_worktree_paths() {
        let dir = tempfile::tempdir().unwrap();
        for bytes in [vec![0], vec![0xff], vec![b'a'; MAX_EDIT_BYTES + 1]] {
            std::fs::write(dir.path().join("f"), bytes).unwrap();
            assert!(key(dir.path(), "f").read().is_err());
        }
        for p in ["/etc/passwd", "../f", ".git/config", "", "."] {
            assert!(key(dir.path(), p).read().is_err());
        }
    }
    #[cfg(unix)]
    #[test]
    fn refuses_links_and_a_swapped_parent_on_save() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let sub = a.path().join("src");
        std::fs::create_dir(&sub).unwrap();
        for dir in [sub.as_path(), b.path()] {
            std::fs::write(dir.join("f"), "original").unwrap();
        }
        let (doc, original) = key(a.path(), "src/f").read().unwrap();
        std::fs::rename(&sub, a.path().join("old")).unwrap();
        std::os::unix::fs::symlink(b.path(), &sub).unwrap();
        assert!(doc.write(&original, "oops").is_err());
        std::os::unix::fs::symlink(b.path().join("f"), a.path().join("link")).unwrap();
        assert!(key(a.path(), "link").read().is_err());
        assert_eq!(std::fs::read(b.path().join("f")).unwrap(), b"original");
    }
}

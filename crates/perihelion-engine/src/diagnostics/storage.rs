//! Fixed seven-slot local ring. This module never enumerates the data directory,
//! follows a Unix symlink, appends to a hard link, or unlinks an unknown name.
use super::{Event, RETENTION_DAYS, SCHEMA};
use std::{
    fs::{File, Metadata},
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub(super) const MAX_SLOT_BYTES: u64 = 128 * 1024;
pub(super) const FOLDER: &str = "local-diagnostics-v1";
const NAMES: [&str; RETENTION_DAYS as usize] = [
    "slot-0.ndjson",
    "slot-1.ndjson",
    "slot-2.ndjson",
    "slot-3.ndjson",
    "slot-4.ndjson",
    "slot-5.ndjson",
    "slot-6.ndjson",
];

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) struct Slots {
    base: PathBuf,
    last_day: Option<u32>,
}
impl Slots {
    pub(super) fn new(base: PathBuf) -> Self {
        Self {
            base,
            last_day: None,
        }
    }

    pub(super) fn append(&mut self, event: Event) -> io::Result<bool> {
        if self.last_day != Some(event.utc_day) {
            self.purge_expired(event.utc_day)?;
            self.last_day = Some(event.utc_day);
        }
        let Some(dir) = Directory::open(&self.base, true)? else {
            return Err(invalid());
        };
        let name = NAMES[event.utc_day as usize % NAMES.len()];
        let mut file = dir.slot(name, true)?.ok_or_else(invalid)?;
        // Two desktops pointing at the same data folder should not overfill a slot.
        // Contention drops a sample; the application never waits for the other writer.
        #[cfg(unix)]
        if rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
            return Ok(false);
        }
        let mut row = serde_json::to_vec(&event).map_err(io::Error::other)?;
        row.push(b'\n');
        if file.metadata()?.len().saturating_add(row.len() as u64) > MAX_SLOT_BYTES {
            return Ok(false);
        }
        let written = file.write_all(&row);
        // Closing isn't enough: a process forked meanwhile still holds the
        // descriptor until it execs, and the next sample would be dropped.
        #[cfg(unix)]
        let _ = rustix::fs::flock(&file, rustix::fs::FlockOperation::Unlock);
        written.map(|()| true)
    }

    pub(super) fn purge_expired(&self, today: u32) -> io::Result<()> {
        let Some(dir) = Directory::open(&self.base, false)? else {
            return Ok(());
        };
        scan(|name| {
            if let Some(file) = dir.slot(name, false)? {
                let day = file
                    .metadata()?
                    .modified()?
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_secs()
                    / 86_400;
                if (u64::from(today)).saturating_sub(day) >= u64::from(RETENTION_DAYS) {
                    dir.remove(name)?;
                }
            }
            Ok(())
        })
    }

    pub(super) fn read_events(&self, today: u32, mut visit: impl FnMut(Event)) -> io::Result<()> {
        let Some(dir) = Directory::open(&self.base, false)? else {
            return Ok(());
        };
        scan(|name| {
            if let Some(file) = dir.slot(name, false)? {
                let reader = BufReader::new(file.take(MAX_SLOT_BYTES));
                for line in reader.split(b'\n') {
                    if let Ok(event) = serde_json::from_slice::<Event>(&line?)
                        && event.schema == SCHEMA
                        && event.utc_day <= today
                        && today - event.utc_day < RETENTION_DAYS
                    {
                        visit(event);
                    }
                }
            }
            Ok(())
        })
    }

    pub(super) fn clear(&mut self) -> io::Result<()> {
        self.last_day = None;
        let Some(dir) = Directory::open(&self.base, false)? else {
            return Ok(());
        };
        scan(|name| dir.remove(name))
    }
}

/// Continue through broken slots so an injected path won't prevent other files clearing.
fn scan(mut visit: impl FnMut(&'static str) -> io::Result<()>) -> io::Result<()> {
    let mut first = None;
    for name in NAMES {
        if let Err(error) = visit(name) {
            first.get_or_insert(error);
        }
    }
    first.map_or(Ok(()), Err)
}

fn check_file(meta: &Metadata) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if meta.nlink() != 1 {
            return Err(invalid());
        }
    }
    if !meta.is_file() || meta.len() > MAX_SLOT_BYTES {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(unix)]
struct Directory(rustix::fd::OwnedFd);
#[cfg(unix)]
impl Directory {
    fn open(base: &Path, create: bool) -> io::Result<Option<Self>> {
        use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let Some(base) = optional(open(base, flags, Mode::empty()).map_err(io::Error::from))?
        else {
            return Ok(None);
        };
        if create {
            match mkdirat(&base, FOLDER, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        optional(
            openat(&base, FOLDER, flags, Mode::empty())
                .map(Self)
                .map_err(io::Error::from),
        )
    }

    fn slot(&self, name: &str, append: bool) -> io::Result<Option<File>> {
        use rustix::fs::{Mode, OFlags, openat};
        // NONBLOCK keeps a swap to a FIFO from blocking the writer or a preview.
        let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let flags = flags
            | if append {
                OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND
            } else {
                OFlags::RDONLY
            };
        let Some(file) = optional(
            openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR)
                .map(File::from)
                .map_err(io::Error::from),
        )?
        else {
            return Ok(None);
        };
        check_file(&file.metadata()?)?;
        Ok(Some(file))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        use rustix::fs::{AtFlags, FileType, statat, unlinkat};
        if let Some(file) =
            optional(statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from))?
        {
            if FileType::from_raw_mode(file.st_mode) != FileType::RegularFile || file.st_nlink != 1
            {
                return Err(invalid());
            }
            // unlinkat doesn't follow name even if it changes between inspection and unlink.
            optional(unlinkat(&self.0, name, AtFlags::empty()).map_err(io::Error::from))?;
        }
        Ok(())
    }
}

#[cfg(not(unix))]
struct Directory(PathBuf);
#[cfg(not(unix))]
impl Directory {
    fn open(base: &Path, create: bool) -> io::Result<Option<Self>> {
        let dir = base.join(FOLDER);
        if create {
            match std::fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        match optional(std::fs::symlink_metadata(&dir))? {
            Some(meta) if meta.is_dir() => Ok(Some(Self(dir))),
            Some(_) => Err(invalid()),
            None => Ok(None),
        }
    }

    fn slot(&self, name: &str, append: bool) -> io::Result<Option<File>> {
        let path = self.0.join(name);
        if let Some(meta) = optional(std::fs::symlink_metadata(&path))? {
            check_file(&meta)?;
        }
        let mut options = std::fs::OpenOptions::new();
        if append {
            options.append(true).create(true);
        } else {
            options.read(true);
        }
        // FILE_FLAG_OPEN_REPARSE_POINT: inspect an opened link, never its target.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            options.custom_flags(0x0020_0000);
        }
        let Some(file) = optional(options.open(path))? else {
            return Ok(None);
        };
        check_file(&file.metadata()?)?;
        Ok(Some(file))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        let path = self.0.join(name);
        if let Some(meta) = optional(std::fs::symlink_metadata(&path))? {
            if !meta.is_file() {
                return Err(invalid());
            }
            optional(std::fs::remove_file(path))?;
        }
        Ok(())
    }
}

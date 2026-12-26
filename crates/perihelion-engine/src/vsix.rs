//! A VSIX is a ZIP: its directory is checked and the few files asked for are
//! read into memory. Nothing is ever written or run, and no name in it is a path.
//! The package is untrusted; the limits and messages are T3 Code's.

use std::collections::HashMap;

use miniz_oxide::inflate::{TINFLStatus, decompress_to_vec_with_limit};

const MAX_ENTRIES: usize = 5_000;
const MAX_UNCOMPRESSED: u64 = 100 * 1024 * 1024;
const MAX_RATIO: u64 = 200;
const MAX_PATH: usize = 1_024;
const INVALID: &str = "That extension package has an invalid ZIP directory.";

struct Entry {
    method: u16,
    encrypted: bool,
    packed: usize,
    unpacked: usize,
    header: usize,
}

pub(crate) struct Vsix<'a> {
    bytes: &'a [u8],
    /// Where the directory begins: no member's data reaches past it.
    data_end: usize,
    entries: HashMap<String, Entry>,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// `path` of a theme file, read from the folder of `relative_to` (a member name,
/// or `extension/`). It never leaves `extension/`.
pub(crate) fn package_path(path: &str, relative_to: &str) -> Result<String, String> {
    let unsafe_path = || "Theme path is not a safe relative package path.".to_owned();
    let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    if path.len() > MAX_PATH || path.contains('\0') || path.starts_with('/') || drive {
        return Err(unsafe_path());
    }
    let mut segments: Vec<&str> = relative_to.split('/').collect();
    segments.pop();
    for segment in path.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." if segments.len() <= 1 => {
                return Err("Theme path escapes the extension package.".into());
            }
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    if segments.first() != Some(&"extension") {
        segments.insert(0, "extension");
    }
    Ok(segments.join("/"))
}

/// Whether a member's name would leave the folder it was unpacked in.
fn leaves(name: &str) -> bool {
    name.starts_with(['/', '\\'])
        || name.as_bytes().get(1) == Some(&b':')
        || name.contains('\0')
        || name.split(['/', '\\']).any(|segment| segment == "..")
}

impl<'a> Vsix<'a> {
    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self, String> {
        let end = bytes
            .len()
            .checked_sub(22)
            .and_then(|last| {
                (last.saturating_sub(usize::from(u16::MAX))..=last)
                    .rev()
                    .find(|&at| {
                        bytes[at..].starts_with(b"PK\x05\x06")
                            && u16_at(bytes, at + 20).is_some_and(|comment| {
                                at + 22 + usize::from(comment) == bytes.len()
                            })
                    })
            })
            .ok_or("That extension package has no ZIP directory.")?;
        let size = u32_at(bytes, end + 12).ok_or(INVALID)? as usize;
        let start = u32_at(bytes, end + 16).ok_or(INVALID)? as usize;
        if start.checked_add(size) != Some(end) {
            return Err(INVALID.into());
        }
        let mut entries = HashMap::new();
        let (mut at, mut count, mut total) = (start, 0, 0u64);
        while at < end {
            if at + 46 > end || !bytes[at..].starts_with(b"PK\x01\x02") {
                return Err(INVALID.into());
            }
            count += 1;
            if count > MAX_ENTRIES {
                return Err("That extension package has too many files.".into());
            }
            let packed = u32_at(bytes, at + 20).ok_or(INVALID)?;
            let unpacked = u32_at(bytes, at + 24).ok_or(INVALID)?;
            if packed == u32::MAX || unpacked == u32::MAX {
                return Err("That extension package has unsupported ZIP64 metadata.".into());
            }
            total += u64::from(unpacked);
            if total > MAX_UNCOMPRESSED {
                return Err("That extension package expands beyond the safe import limit.".into());
            }
            if u64::from(unpacked) > u64::from(packed) * MAX_RATIO {
                return Err("That extension package has an unsafe compression ratio.".into());
            }
            let length = |field| u16_at(bytes, at + field).map(usize::from).ok_or(INVALID);
            let name_end = at + 46 + length(28)?;
            let next = name_end + length(30)? + length(32)?;
            if next > end {
                return Err(INVALID.into());
            }
            let name = String::from_utf8_lossy(&bytes[at + 46..name_end]);
            if leaves(&name) {
                return Err("Theme path escapes the extension package.".into());
            }
            entries.insert(
                name.into_owned(),
                Entry {
                    method: u16_at(bytes, at + 10).ok_or(INVALID)?,
                    encrypted: u16_at(bytes, at + 8).ok_or(INVALID)? & 1 != 0,
                    packed: packed as usize,
                    unpacked: unpacked as usize,
                    header: u32_at(bytes, at + 42).ok_or(INVALID)? as usize,
                },
            );
            at = next;
        }
        Ok(Self {
            bytes,
            data_end: start,
            entries,
        })
    }

    /// The text of member `name`, at most `limit` bytes of it.
    pub(crate) fn text(&self, name: &str, label: &str, limit: usize) -> Result<String, String> {
        let entry = self
            .entries
            .get(name)
            .ok_or_else(|| format!("{label} is missing from the extension package."))?;
        let too_large = || format!("{label} is too large.");
        if entry.unpacked > limit {
            return Err(too_large());
        }
        let broken = || format!("{label} could not be unpacked.");
        let header = entry.header;
        let local = self.bytes.get(header..).ok_or_else(broken)?;
        if entry.encrypted || !local.starts_with(b"PK\x03\x04") {
            return Err(broken());
        }
        let length = |field| u16_at(local, field).map(usize::from).ok_or_else(broken);
        let from = header + 30 + length(26)? + length(28)?;
        let data = from
            .checked_add(entry.packed)
            .filter(|&to| to <= self.data_end)
            .and_then(|to| self.bytes.get(from..to))
            .ok_or_else(broken)?;
        // The directory's size is a claim: the limit is on what comes out.
        let unpacked = match entry.method {
            0 => data.to_vec(),
            8 => decompress_to_vec_with_limit(data, limit).map_err(|error| match error.status {
                TINFLStatus::HasMoreOutput => too_large(),
                _ => broken(),
            })?,
            _ => return Err(broken()),
        };
        if unpacked.len() != entry.unpacked {
            return Err(broken());
        }
        Ok(String::from_utf8_lossy(&unpacked).into_owned())
    }
}

//! Freedesktop Trash metadata codec, preserving raw filesystem path bytes.
//! Kept separate from storage and presentation so native listing/restore and
//! checked portal transfers can use exactly the same representation.
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub const MAX_INFO: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataError {
    TooLarge,
    Header,
    MissingPath,
    MissingDate,
    Escape,
    UnsafePath,
    InvalidDate,
}
impl fmt::Display for MetadataError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "invalid Trash metadata: {self:?}")
    }
}
impl std::error::Error for MetadataError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashInfo {
    /// Absolute for the home Trash, relative to the mountpoint for a volume.
    pub path: PathBuf,
    /// Existing metadata may contain non-UTF-8 date text. Presentation decides
    /// how to display it; the storage codec never rewrites those bytes.
    pub deletion_date: Vec<u8>,
}

#[must_use]
pub fn encode_path(path: &Path) -> String {
    let mut out = String::new();
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(&mut out, "%{byte:02X}").expect("writing a string");
        }
    }
    out
}

pub fn decode_path(bytes: &[u8]) -> Result<PathBuf, MetadataError> {
    decode_with(bytes, true)
}
/// Preserve native readers' historical lexical path acceptance. This does not
/// supply admission for a scoped transfer; checked writers use normalized names.
pub fn decode_native_path(bytes: &[u8]) -> Result<PathBuf, MetadataError> {
    decode_with(bytes, false)
}
fn decode_with(bytes: &[u8], checked: bool) -> Result<PathBuf, MetadataError> {
    if bytes.len() > MAX_INFO {
        return Err(MetadataError::TooLarge);
    }
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes
                .get(index + 1..index + 3)
                .ok_or(MetadataError::Escape)?;
            let digit = |byte: u8| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            };
            decoded.push(
                digit(hex[0]).ok_or(MetadataError::Escape)? * 16
                    + digit(hex[1]).ok_or(MetadataError::Escape)?,
            );
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let path = PathBuf::from(OsString::from_vec(decoded));
    if (checked && !safe_path(path.as_os_str().as_bytes())) || (!checked && !native_path(&path)) {
        return Err(MetadataError::UnsafePath);
    }
    Ok(path)
}

fn native_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.as_os_str().as_bytes().contains(&0)
        && !path.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
}
fn safe_path(raw: &[u8]) -> bool {
    if raw.is_empty() || raw == b"/" || raw.contains(&0) {
        return false;
    }
    let raw = raw.strip_prefix(b"/").unwrap_or(raw);
    raw.split(|byte| *byte == b'/')
        .all(|part| !part.is_empty() && part != b"." && part != b"..")
}

/// Newly written deletion dates use the spec's local, zone-less civil form.
/// Callers supply the time; this crate never reads the clock or environment.
pub fn validate_deletion_date(date: &str) -> Result<(), MetadataError> {
    let bytes = date.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(MetadataError::InvalidDate);
    }
    let part = |start, end| -> Result<u32, MetadataError> {
        let value: &[u8] = &bytes[start..end];
        if !value.iter().all(u8::is_ascii_digit) {
            return Err(MetadataError::InvalidDate);
        }
        Ok(value
            .iter()
            .fold(0, |number, byte| number * 10 + u32::from(byte - b'0')))
    };
    let year = part(0, 4)?;
    let month = part(5, 7)?;
    let day = part(8, 10)?;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => return Err(MetadataError::InvalidDate),
    };
    if year == 0
        || day == 0
        || day > days
        || part(11, 13)? > 23
        || part(14, 16)? > 59
        || part(17, 19)? > 59
    {
        return Err(MetadataError::InvalidDate);
    }
    Ok(())
}

pub fn serialize(path: &Path, deletion_date: &str) -> Result<Vec<u8>, MetadataError> {
    if path.as_os_str().len() > MAX_INFO {
        return Err(MetadataError::TooLarge);
    }
    if !safe_path(path.as_os_str().as_bytes()) {
        return Err(MetadataError::UnsafePath);
    }
    validate_deletion_date(deletion_date)?;
    let bytes = format!(
        "[Trash Info]\nPath={}\nDeletionDate={deletion_date}\n",
        encode_path(path)
    )
    .into_bytes();
    if bytes.len() > MAX_INFO {
        return Err(MetadataError::TooLarge);
    }
    Ok(bytes)
}

/// Parse existing native metadata without changing its extension/first-key
/// behavior or demanding a date format older writers may not have used.
pub fn parse(bytes: &[u8]) -> Result<TrashInfo, MetadataError> {
    parse_with(bytes, true)
}
pub fn parse_native(bytes: &[u8]) -> Result<TrashInfo, MetadataError> {
    parse_with(bytes, false)
}
fn parse_with(bytes: &[u8], checked: bool) -> Result<TrashInfo, MetadataError> {
    if bytes.len() > MAX_INFO {
        return Err(MetadataError::TooLarge);
    }
    let mut lines = bytes
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    if lines.next() != Some(b"[Trash Info]".as_slice()) {
        return Err(MetadataError::Header);
    }
    let mut path = None;
    let mut deletion_date = None;
    for line in lines {
        if path.is_none() {
            path = line.strip_prefix(b"Path=");
        }
        if deletion_date.is_none() {
            deletion_date = line.strip_prefix(b"DeletionDate=");
        }
    }
    Ok(TrashInfo {
        path: decode_with(path.ok_or(MetadataError::MissingPath)?, checked)?,
        deletion_date: deletion_date.ok_or(MetadataError::MissingDate)?.to_vec(),
    })
}

pub fn original(
    info: &TrashInfo,
    base: &Path,
    home: bool,
    trash_root: &Path,
) -> Result<PathBuf, MetadataError> {
    original_with(info, base, home, trash_root, true)
}
/// Native listing/restore keeps its existing codec acceptance separately from
/// checked admission, while sharing decoding and freedesktop resolution.
pub fn original_native(
    info: &TrashInfo,
    base: &Path,
    home: bool,
    trash_root: &Path,
) -> Result<PathBuf, MetadataError> {
    original_with(info, base, home, trash_root, false)
}
fn original_with(
    info: &TrashInfo,
    base: &Path,
    home: bool,
    trash_root: &Path,
    checked: bool,
) -> Result<PathBuf, MetadataError> {
    if checked
        && (!crate::mounts::normalized_absolute(base)
            || !crate::mounts::normalized_absolute(trash_root))
    {
        return Err(MetadataError::UnsafePath);
    }
    if (checked && !safe_path(info.path.as_os_str().as_bytes()))
        || (!checked && !native_path(&info.path))
    {
        return Err(MetadataError::UnsafePath);
    }
    if !home && info.path.is_absolute() {
        return Err(MetadataError::UnsafePath);
    }
    let original = if info.path.is_absolute() {
        info.path.clone()
    } else {
        base.join(&info.path)
    };
    if original.file_name().is_none() || original.starts_with(trash_root) {
        return Err(MetadataError::UnsafePath);
    }
    Ok(original)
}

#[must_use]
pub fn note_name(name: &OsStr) -> OsString {
    let mut name = name.to_owned();
    name.push(".trashinfo");
    name
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "metadata_compat_tests.rs"]
mod compat_tests;

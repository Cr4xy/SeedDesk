//! Mount namespace evidence, read without probing any mounted storage.
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// Supported-operation limits, not configurable worker/admission settings.
/// Refuse a larger namespace instead of allocating or traversing without bound.
pub const MAX_MOUNTINFO_BYTES: usize = 1024 * 1024;
pub const MAX_MOUNTS: usize = 8192;
pub const MAX_ANCESTOR_LINKS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountLimit {
    Bytes,
    Rows,
    AncestorLinks,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountIdentity {
    pub id: u64,
    pub parent_id: u64,
    /// Exact decoded kernel display, including a possible //deleted marker.
    pub root: PathBuf,
    pub root_deleted: bool,
    pub mount_point: PathBuf,
    pub fs_type: Vec<u8>,
    pub read_only: bool,
    /// Device major:minor stays allocated while any mount (even detached/busy) lives, unlike
    /// reusable mount IDs.
    pub device: Vec<u8>,
    pub source: Vec<u8>,
}

impl MountIdentity {
    /// This scoped operation requires local Unix ownership and permissions.
    /// Unknown types, all FUSE types and network storage fail closed.
    #[must_use]
    pub fn supports_checked_trash(&self) -> bool {
        !self.read_only && self.supports_local_files()
    }

    /// Read-only ancestors may be traversed to a writable child mount. This
    /// classifies the kind only; it never authorizes a write on that ancestor.
    #[must_use]
    pub fn supports_local_files(&self) -> bool {
        !self.root_deleted
            && matches!(
                self.fs_type.as_slice(),
                b"ext2"
                    | b"ext3"
                    | b"ext4"
                    | b"btrfs"
                    | b"xfs"
                    | b"f2fs"
                    | b"bcachefs"
                    | b"zfs"
                    | b"jfs"
                    | b"reiserfs"
                    | b"nilfs2"
                    | b"tmpfs"
                    | b"ramfs"
                    | b"overlay"
            )
    }
}

#[derive(Debug)]
pub enum MountError {
    Io(io::Error),
    Limit(MountLimit),
    Malformed,
    DuplicateId,
    Cycle,
    Empty,
    InvalidPath,
    UnknownPath,
    AmbiguousPath,
    IdentityChanged,
    MountRoot,
    ReadOnly,
    Unsupported,
}
impl fmt::Display for MountError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(out, "could not read mount namespace: {error}"),
            other => write!(out, "mount admission refused: {other:?}"),
        }
    }
}
impl std::error::Error for MountError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct MountTable {
    visible: Vec<MountIdentity>,
}
impl MountTable {
    pub fn read_current() -> Result<Self, MountError> {
        let file = std::fs::File::open("/proc/self/mountinfo").map_err(MountError::Io)?;
        Self::from_bytes(&read_bounded(file)?)
    }

    /// Reads /proc/self/mountinfo with native legacy-table tolerance, supplying no entry authority
    /// or checked admission.
    /// Native receipt inspection must still compare its held descriptors and names.
    pub fn read_native() -> Result<Self, MountError> {
        let bytes = std::fs::read("/proc/self/mountinfo").map_err(MountError::Io)?;
        Ok(Self {
            visible: parse_rows(&bytes, false)?,
        })
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MountError> {
        Ok(Self {
            visible: parse_rows(bytes, true)?,
        })
    }

    #[must_use]
    pub fn mounts(&self) -> &[MountIdentity] {
        &self.visible
    }

    pub fn mount_for(&self, path: &Path) -> Result<&MountIdentity, MountError> {
        if !normalized_absolute(path) {
            return Err(MountError::InvalidPath);
        }
        let length = self
            .visible
            .iter()
            .filter(|mount| path.starts_with(&mount.mount_point))
            .map(|mount| mount.mount_point.as_os_str().len())
            .max()
            .ok_or(MountError::UnknownPath)?;
        let mut matches = self.visible.iter().filter(|mount| {
            path.starts_with(&mount.mount_point) && mount.mount_point.as_os_str().len() == length
        });
        let selected = matches.next().ok_or(MountError::UnknownPath)?;
        if matches.next().is_some() {
            return Err(MountError::AmbiguousPath);
        }
        Ok(selected)
    }

    /// The kernel mount ID from the held descriptor must agree with the
    /// visible logical path. Device numbers alone cannot prove this.
    pub fn select_checked(&self, path: &Path, mount_id: u64) -> Result<&MountIdentity, MountError> {
        let mount = self.mount_for(path)?;
        if mount.id != mount_id {
            return Err(MountError::IdentityChanged);
        }
        if path == mount.mount_point {
            return Err(MountError::MountRoot);
        }
        if mount.read_only {
            return Err(MountError::ReadOnly);
        }
        if !mount.supports_checked_trash() {
            return Err(MountError::Unsupported);
        }
        Ok(mount)
    }
}

/// Read one extra byte only to distinguish an exact-fit table from excess.
fn read_bounded(reader: impl Read) -> Result<Vec<u8>, MountError> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_MOUNTINFO_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(MountError::Io)?;
    if bytes.len() > MAX_MOUNTINFO_BYTES {
        return Err(MountError::Limit(MountLimit::Bytes));
    }
    Ok(bytes)
}

/// Check raw components, rather than `Path::components`, which normalizes
/// away interior `.` and repeated separators before a caller can reject them.
#[must_use]
pub fn normalized_absolute(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    if bytes == b"/" {
        return true;
    }
    bytes.starts_with(b"/")
        && !bytes.contains(&0)
        && bytes[1..]
            .split(|byte| *byte == b'/')
            .all(|part| !part.is_empty() && part != b"." && part != b"..")
}

fn decoded_bytes(raw: &[u8]) -> Result<Vec<u8>, MountError> {
    let mut bytes = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'\\' {
            let digits = raw.get(index + 1..index + 4).ok_or(MountError::Malformed)?;
            if !digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                return Err(MountError::Malformed);
            }
            let value = (u16::from(digits[0] - b'0') << 6)
                | (u16::from(digits[1] - b'0') << 3)
                | u16::from(digits[2] - b'0');
            bytes.push(u8::try_from(value).map_err(|_| MountError::Malformed)?);
            index += 4;
        } else {
            bytes.push(raw[index]);
            index += 1;
        }
    }
    Ok(bytes)
}

fn decoded_path(raw: &[u8]) -> Result<PathBuf, MountError> {
    let path = PathBuf::from(OsString::from_vec(decoded_bytes(raw)?));
    if !normalized_absolute(&path) {
        return Err(MountError::Malformed);
    }
    Ok(path)
}

/// A deleted bind root is kernel display evidence, not a pathname to open.
/// Preserve its bytes and mark that mount unsupported; do not discard the
/// unrelated local namespace. A real component named "deleted" remains valid.
fn decoded_root(raw: &[u8]) -> Result<(PathBuf, bool), MountError> {
    let bytes = decoded_bytes(raw)?;
    let (path_bytes, deleted) = match bytes.strip_suffix(b"//deleted") {
        Some(prefix) => (prefix, true),
        None => (bytes.as_slice(), false),
    };
    if !normalized_absolute(Path::new(std::ffi::OsStr::from_bytes(path_bytes))) {
        return Err(MountError::Malformed);
    }
    Ok((PathBuf::from(OsString::from_vec(bytes)), deleted))
}

#[cfg(test)]
#[path = "mounts_tests.rs"]
mod tests;

// Both native traversal and checked operations decode one raw table here.
// Admission and legacy fixture tolerance remain separate policy decisions.
pub(crate) fn parse_rows(bytes: &[u8], checked: bool) -> Result<Vec<MountIdentity>, MountError> {
    if checked && bytes.len() > MAX_MOUNTINFO_BYTES {
        return Err(MountError::Limit(MountLimit::Bytes));
    }
    let mut all = Vec::new();
    let mut ids = HashMap::new();
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        if checked && all.len() >= MAX_MOUNTS {
            return Err(MountError::Limit(MountLimit::Rows));
        }
        let fields: Vec<_> = line.split(|byte| *byte == b' ').collect();
        let field = |index| fields.get(index).copied().ok_or(MountError::Malformed);
        let separator = fields.iter().position(|field| *field == b"-");
        if checked && separator.is_none_or(|index| index < 6 || fields.len() != index + 4) {
            return Err(MountError::Malformed);
        }
        let number = |index| -> Result<u64, MountError> {
            std::str::from_utf8(field(index)?)
                .ok()
                .and_then(|text| text.parse().ok())
                .ok_or(MountError::Malformed)
        };
        let id = number(0)?;
        let parent_id = number(1)?;
        let device: Vec<_> = field(2)?.split(|byte| *byte == b':').collect();
        if checked
            && (device.len() != 2
                || device.iter().any(|value| {
                    value.is_empty() || value.iter().any(|byte| !byte.is_ascii_digit())
                }))
        {
            return Err(MountError::Malformed);
        }
        let (root, root_deleted) = if checked {
            decoded_root(field(3)?)?
        } else {
            (PathBuf::from("/"), false)
        };
        let mount_point = if checked {
            decoded_path(field(4)?)?
        } else {
            let path = PathBuf::from(OsString::from_vec(unescape_mount(field(4)?)));
            if !path.is_absolute()
                || path
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir))
            {
                return Err(MountError::Malformed);
            }
            path
        };
        let fs_type = separator
            .and_then(|index| fields.get(index + 1))
            .map_or_else(Vec::new, |kind| kind.to_vec());
        let source = separator
            .and_then(|index| fields.get(index + 2))
            .map_or_else(Vec::new, |source| unescape_mount(source));
        if checked && fs_type.is_empty() {
            return Err(MountError::Malformed);
        }
        let ro = |options: &[u8]| {
            options
                .split(|byte| *byte == b',')
                .any(|option| option == b"ro")
        };
        let read_only =
            checked && (ro(field(5)?) || ro(field(separator.expect("validated separator") + 3)?));
        if ids.insert(id, all.len()).is_some() {
            return Err(MountError::DuplicateId);
        }
        all.push(MountIdentity {
            id,
            parent_id,
            root,
            root_deleted,
            mount_point,
            fs_type,
            read_only,
            device: field(2)?.to_vec(),
            source,
        });
    }
    if all.is_empty() {
        return Err(MountError::Empty);
    }
    // A stack hides the lower mount and the old lower branch's children.
    // Only the branch passing through an overmount remains visible.
    let mut covering: HashMap<u64, HashSet<u64>> = HashMap::new();
    for mount in &all {
        if mount.parent_id == mount.id {
            continue;
        }
        if let Some(&index) = ids.get(&mount.parent_id) {
            let parent: &MountIdentity = &all[index];
            if parent.mount_point == mount.mount_point {
                covering.entry(parent.id).or_default().insert(mount.id);
            }
        }
    }
    let mut visible = Vec::new();
    for mount in &all {
        let mut visited = HashSet::new();
        let mut cursor = mount;
        let mut child = None;
        let mut hidden = false;
        let mut ancestor_links = 0;
        loop {
            if !visited.insert(cursor.id) {
                return Err(MountError::Cycle);
            }
            if let Some(overmounts) = covering.get(&cursor.id) {
                if child.is_none_or(|id| !overmounts.contains(&id)) {
                    hidden = true;
                }
            }
            // A top mount may name itself as its parent in mountinfo.
            if cursor.parent_id == cursor.id {
                break;
            }
            let Some(&index) = ids.get(&cursor.parent_id) else {
                break;
            };
            if checked && ancestor_links >= MAX_ANCESTOR_LINKS {
                return Err(MountError::Limit(MountLimit::AncestorLinks));
            }
            ancestor_links += 1;
            child = Some(cursor.id);
            cursor = &all[index];
        }
        if !hidden {
            visible.push(mount.clone());
        }
    }
    Ok(visible)
}

/// Native mount display decoding retains malformed escape bytes unchanged.
#[must_use]
pub fn unescape_mount(raw: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'\\'
            && index + 3 < raw.len()
            && raw[index + 1..index + 4]
                .iter()
                .all(|byte| (b'0'..=b'7').contains(byte))
        {
            let value = (u16::from(raw[index + 1] - b'0') << 6)
                | (u16::from(raw[index + 2] - b'0') << 3)
                | u16::from(raw[index + 3] - b'0');
            if let Ok(byte) = u8::try_from(value) {
                result.push(byte);
                index += 4;
                continue;
            }
        }
        result.push(raw[index]);
        index += 1;
    }
    result
}

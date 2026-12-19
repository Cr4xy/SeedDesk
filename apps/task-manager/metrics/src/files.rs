//! Where the monitors read the kernel's files from.
//!
//! On this machine that is the filesystem itself: `/proc` and `/sys` as the
//! kernel serves them. Another machine's kernel files are not on this one, so a
//! machine watched over SSH (see Task Manager's `remote` module) is read from a [`Copy`]: the
//! text of every file it sent for one moment, held in memory under the same
//! absolute paths it has there. The monitors ask [`Files`] rather than the
//! filesystem, so one parser and one calculation serve both, and a remote
//! machine's processor load is worked out exactly as this machine's is.
//!
//! A copy has no owners and no links. The two things a monitor learns from
//! the filesystem rather than from a file's text are answered from what the
//! machine sent instead: whether a path exists (a disk's `device` link) and
//! which account a process runs as (its `status` file's `Uid:` line).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The source of every kernel file a monitor reads.
#[derive(Clone, Debug, Default)]
pub enum Files {
    #[default]
    Disk,
    /// Another machine's files, as it sent them for one moment.
    Copy(Arc<Copy>),
}

impl Files {
    pub fn read_to_string(&self, path: &Path) -> Option<String> {
        match self {
            Self::Disk => fs::read_to_string(path).ok(),
            Self::Copy(copy) => copy
                .files
                .get(path)
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned()),
        }
    }

    /// Reads at most limit bytes; files written by other accounts (such as command lines) can be
    /// megabytes long, so only the used prefix is read.
    pub fn read_prefix(&self, path: &Path, limit: usize) -> Option<Vec<u8>> {
        match self {
            Self::Disk => {
                let mut bytes = Vec::new();
                fs::File::open(path)
                    .ok()?
                    .take(u64::try_from(limit).unwrap_or(u64::MAX))
                    .read_to_end(&mut bytes)
                    .ok()?;
                Some(bytes)
            }
            Self::Copy(copy) => copy
                .files
                .get(path)
                .map(|bytes| bytes[..bytes.len().min(limit)].to_vec()),
        }
    }

    pub fn exists(&self, path: &Path) -> bool {
        match self {
            Self::Disk => path.exists(),
            Self::Copy(copy) => {
                copy.files.contains_key(path)
                    || copy.present.contains(path)
                    || copy.children.contains_key(path)
            }
        }
    }

    pub fn entries(&self, directory: &Path) -> Option<Vec<String>> {
        match self {
            Self::Disk => Some(
                fs::read_dir(directory)
                    .ok()?
                    .filter_map(Result::ok)
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .collect(),
            ),
            Self::Copy(copy) => Some(copy.children.get(directory)?.iter().cloned().collect()),
        }
    }

    pub fn owner(&self, process_directory: &Path) -> Option<u32> {
        match self {
            Self::Disk => fs::metadata(process_directory)
                .ok()
                .map(|metadata| metadata.uid()),
            Self::Copy(_) => self
                .read_to_string(&process_directory.join("status"))?
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))?
                .split_whitespace()
                .next()?
                .parse()
                .ok(),
        }
    }

    pub fn copied(&self) -> bool {
        matches!(self, Self::Copy(_))
    }
}

#[derive(Debug, Default)]
pub struct Copy {
    files: HashMap<PathBuf, Vec<u8>>,
    /// Paths the machine said exist without sending their content: links
    /// and directories a monitor only asks about.
    present: HashSet<PathBuf>,
    /// Every directory above a file or a present path, and the names directly
    /// below it, so a copy can be listed like a directory tree.
    children: HashMap<PathBuf, BTreeSet<String>>,
}

impl Copy {
    pub fn insert(&mut self, path: PathBuf, content: Vec<u8>) {
        self.index(&path);
        self.files.insert(path, content);
    }

    pub fn mark_present(&mut self, path: PathBuf) {
        self.index(&path);
        self.present.insert(path);
    }

    #[must_use]
    pub fn bytes(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    fn index(&mut self, path: &Path) {
        let mut child = path;
        while let Some(parent) = child.parent() {
            let Some(name) = child.file_name().and_then(|name| name.to_str()) else {
                return;
            };
            let names = self.children.entry(parent.to_owned()).or_default();
            if !names.insert(name.to_owned()) {
                return;
            }
            child = parent;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_lists_reads_and_finds_what_the_machine_sent() {
        let mut copy = Copy::default();
        copy.insert("/proc/12/stat".into(), b"12 (sh) S".to_vec());
        copy.insert(
            "/proc/12/status".into(),
            b"Name:\tsh\nUid:\t1000\t1000\t1000\t1000\n".to_vec(),
        );
        copy.insert("/proc/7/stat".into(), b"7 (init) S".to_vec());
        copy.mark_present("/sys/block/sda/device".into());
        let files = Files::Copy(Arc::new(copy));

        assert_eq!(
            files.entries(Path::new("/proc")),
            Some(vec!["12".to_owned(), "7".to_owned()])
        );
        assert_eq!(
            files.read_to_string(Path::new("/proc/7/stat")).as_deref(),
            Some("7 (init) S")
        );
        assert_eq!(files.read_prefix(Path::new("/proc/7/cmdline"), 4096), None);
        assert!(files.exists(Path::new("/sys/block/sda/device")));
        assert!(files.exists(Path::new("/sys/block/sda")));
        assert!(!files.exists(Path::new("/sys/block/sdb/device")));
        assert_eq!(
            files.entries(Path::new("/sys/block")),
            Some(vec!["sda".to_owned()])
        );
        assert_eq!(files.entries(Path::new("/nowhere")), None);
        assert_eq!(files.owner(Path::new("/proc/12")), Some(1000));
        assert_eq!(files.owner(Path::new("/proc/7")), None);
        assert!(files.copied());
    }

    #[test]
    fn a_prefix_read_keeps_only_the_beginning_of_a_long_file() {
        let long = (0..1024 * 1024)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let mut copy = Copy::default();
        copy.insert("/proc/9/cmdline".into(), long.clone());
        copy.insert("/proc/8/cmdline".into(), b"short\0".to_vec());
        let files = Files::Copy(Arc::new(copy));
        assert_eq!(
            files.read_prefix(Path::new("/proc/9/cmdline"), 4096),
            Some(long[..4096].to_vec())
        );
        assert_eq!(
            files.read_prefix(Path::new("/proc/8/cmdline"), 4096),
            Some(b"short\0".to_vec())
        );

        let scratch = seeddesk_app_storage::test_support::Directory::new("prefix-read");
        scratch.write("cmdline", &long);
        assert_eq!(
            Files::Disk.read_prefix(&scratch.path.join("cmdline"), 4096),
            Some(long[..4096].to_vec())
        );
        assert_eq!(
            Files::Disk.read_prefix(&scratch.path.join("absent"), 4096),
            None
        );
    }
}

//! Exact build-input stamps used to invalidate stale acceptance.

use crate::ChatWorkspace;
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildInputFileStamp {
    Missing,
    Inaccessible(i32),
    Present {
        device: u64,
        inode: u64,
        mode: u32,
        bytes: u64,
        modified_seconds: i64,
        modified_nanoseconds: i64,
        changed_seconds: i64,
        changed_nanoseconds: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildInputStamp {
    head_oid: String,
    files: Vec<BuildInputFileStamp>,
}

pub fn build_input_file_stamp(path: &Path) -> BuildInputFileStamp {
    match fs::symlink_metadata(path) {
        Ok(metadata) => BuildInputFileStamp::Present {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            bytes: metadata.len(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => BuildInputFileStamp::Missing,
        Err(error) => BuildInputFileStamp::Inaccessible(error.raw_os_error().unwrap_or(0)),
    }
}

pub fn release_output_stamp(release: &Path, head_oid: &str) -> BuildInputStamp {
    let mut paths = vec![release.to_path_buf()];
    if let Ok(entries) = fs::read_dir(release) {
        let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
        entries.sort_by_key(fs::DirEntry::file_name);
        paths.extend(entries.into_iter().map(|entry| entry.path()));
    }
    BuildInputStamp {
        head_oid: head_oid.to_owned(),
        files: paths
            .into_iter()
            .map(|path| build_input_file_stamp(&path))
            .collect(),
    }
}

pub fn build_input_stamp(workspace: &ChatWorkspace, head_oid: &str) -> BuildInputStamp {
    release_output_stamp(&workspace.path.join("target/release"), head_oid)
}

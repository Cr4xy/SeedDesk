//! A directory of files the desktop writes for programs it does not draw — a
//! GTK theme, the faces a theme names — where those programs look for such
//! things, under a name the files' own bytes decide.
//!
//! The name hashes every file's path and bytes, so a directory under it holds
//! exactly those files, and other content is another name. The whole
//! directory is written beside its place under a scratch name and renamed
//! into it, so a generated name only ever names a complete directory. A
//! marker file in each says the desktop wrote it: an earlier directory is
//! removed only when both its name and its marker say so, and everything else
//! in the same place is left alone.

use std::{
    fs,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub type File<'a> = (&'a str, &'a [u8]);

/// The most a marker file may hold for its directory to count as the
/// desktop's: a marker is a few lines, and a reader never reads more.
const MARKER_LIMIT: u64 = 8192;

pub struct Kind {
    pub prefix: &'static str,
    pub scratch: &'static str,
    pub marker_file: &'static str,
    pub marker: &'static str,
}

impl Kind {
    /// The name a directory holding exactly `files` is installed under. The
    /// digest covers each file's path and length as well as its bytes, so
    /// different file boundaries never hash alike.
    pub fn name(&self, files: &[File<'_>]) -> String {
        let mut digest = 0xcbf2_9ce4_8422_2325_u64;
        for (path, content) in files {
            for byte in path
                .bytes()
                .chain([0])
                .chain((content.len() as u64).to_le_bytes())
                .chain(content.iter().copied())
            {
                digest = (digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        format!("{}{digest:016x}", self.prefix)
    }

    pub fn ours(&self, path: &Path) -> bool {
        let marker = path.join(self.marker_file);
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(self.prefix))
            .is_some_and(|digest| {
                digest.len() == 16
                    && digest
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            && fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
            && fs::symlink_metadata(&marker)
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MARKER_LIMIT)
            && fs::File::open(&marker).is_ok_and(|file| {
                let mut text = String::new();
                file.take(MARKER_LIMIT + 1)
                    .read_to_string(&mut text)
                    .is_ok()
                    && text.len() as u64 <= MARKER_LIMIT
                    && text.lines().any(|line| line == self.marker)
            })
    }

    /// Removes every directory of this kind the desktop wrote in `root` but
    /// `keep`.
    pub fn retire(&self, root: &Path, keep: Option<&str>) -> io::Result<()> {
        if !root.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if keep.is_some_and(|name| entry.file_name() == name) {
                continue;
            }
            if self.ours(&entry.path()) {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    /// Writes `files` as the directory `name` in `root`, unless it already
    /// holds exactly them: whole, beside its place, then renamed into it. A
    /// directory of that name the desktop did not write is never replaced.
    pub fn install(&self, root: &Path, name: &str, files: &[File<'_>]) -> io::Result<()> {
        fs::create_dir_all(root)?;
        let target = root.join(name);
        if installed(&target, files) {
            return Ok(());
        }
        if fs::symlink_metadata(&target).is_ok() {
            if !self.ours(&target) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the generated name is occupied by another file",
                ));
            }
            fs::remove_dir_all(&target)?;
        }
        let scratch = tempfile::Builder::new()
            .prefix(self.scratch)
            .tempdir_in(root)?;
        fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o755))?;
        for (path, content) in files {
            let written = scratch.path().join(path);
            if let Some(parent) = written.parent() {
                fs::create_dir_all(parent)?;
            }
            seeddesk_atomic_file::write(written, content)?;
        }
        // Drop removes the scratch on a failed rename, too.
        fs::rename(scratch.path(), &target)
    }
}

pub fn installed(root: &Path, files: &[File<'_>]) -> bool {
    fs::symlink_metadata(root).is_ok_and(|metadata| metadata.is_dir())
        && files.iter().all(|(path, content)| {
            let path = root.join(path);
            fs::symlink_metadata(&path)
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == content.len() as u64)
                && fs::File::open(&path).is_ok_and(|file| {
                    let mut bytes = Vec::new();
                    file.take(content.len() as u64 + 1)
                        .read_to_end(&mut bytes)
                        .is_ok()
                        && bytes == *content
                })
        })
}

/// Checks only precomputed `(relative_name, byte_len)` pairs for repeated
/// polling: because generated names are content-addressed and atomically
/// installed, matching name and sizes imply exact bytes without re-reading
/// source bundle files.
pub fn present_sizes(root: &Path, files: &[(String, u64)]) -> bool {
    fs::symlink_metadata(root).is_ok_and(|metadata| metadata.is_dir())
        && files.iter().all(|(path, len)| {
            fs::symlink_metadata(root.join(path))
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == *len)
        })
}

//! The source repository's shared state is never a test fixture.
//!
//! Protect the real Git directories before the seal clones kept paths, so a
//! checkout rebound under another spelling cannot retain an unprotected view.
//! Tests create their own repositories after entering the seal.

use super::*;

const MOST_WRITABLE: usize = 8;

pub(super) struct Repository {
    directories: Vec<CString>,
    marker: Option<CString>,
    state: Vec<Emptied<CString>>,
    lease: Vec<CString>,
    writable: Vec<(CString, CString)>,
}

impl Repository {
    pub(super) fn plan(
        checkout: &Path,
        kept: &[PathBuf],
        writable: &[PathBuf],
    ) -> io::Result<Self> {
        let directories = git_directories(checkout)?;
        let marker = checkout.join(".git");
        let marker_path = match std::fs::metadata(&marker) {
            Ok(metadata) if metadata.is_file() => Some(marker.canonicalize()?),
            Ok(_) => None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut lease: Vec<PathBuf> = admission::lease_file()
            .into_iter()
            .map(|path| path.canonicalize().map(|real| [path, real]))
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        lease.sort();
        lease.dedup();
        let kept = kept
            .iter()
            .chain(&lease)
            .map(|path| path.canonicalize().map(|real| [path.clone(), real]))
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let mut states = Vec::new();
        for directory in &directories {
            if let Some(state) = existing_directory(&directory.join("seeddesk"))? {
                if !states.contains(&state) {
                    states.push(state);
                }
            }
        }
        let planned_state = states
            .iter()
            .filter(|path| {
                !states
                    .iter()
                    .any(|other| other != *path && path.starts_with(other))
            })
            .map(|path| {
                // A frozen checkout or its executable can live inside this
                // state. Keep only paths below it: an enclosing checkout or
                // fixture must not retain the whole state with its proofs.
                let below = kept
                    .iter()
                    .filter(|kept| kept.starts_with(path))
                    .cloned()
                    .collect::<Vec<_>>();
                Seal::plan_emptied(path, c"mode=0755", &below)?.ok_or_else(|| {
                    io::Error::other("Git state cannot be kept whole in a sealed test")
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut writable_mounts: Vec<(PathBuf, PathBuf)> = Vec::new();
        if !writable.is_empty() {
            let checkout_real = checkout.canonicalize()?;
            for candidate in writable {
                let real =
                    checkout_artifact_directory(candidate, checkout, true, "writable output")?;
                if checkout_real.starts_with(&real)
                    || directories
                        .iter()
                        .any(|directory| directory.starts_with(&real))
                    || states.iter().any(|state| state.starts_with(&real))
                    || marker_path
                        .as_ref()
                        .is_some_and(|marker| marker.starts_with(&real))
                    || lease.iter().any(|lease| lease.starts_with(&real))
                {
                    return Err(io::Error::other(
                        "writable output cannot contain protected repository state",
                    ));
                }
                if let Some(state) = planned_state
                    .iter()
                    .find(|state| real.starts_with(&state.directory))
                {
                    for (source, target) in &state.bindings {
                        if let Ok(relative) = real.strip_prefix(source) {
                            let bound = target.join(relative);
                            if !writable_mounts
                                .iter()
                                .any(|(_, existing)| existing == &bound)
                            {
                                writable_mounts.push((real.clone(), bound));
                            }
                        }
                    }
                } else if directories
                    .iter()
                    .any(|directory| real.starts_with(directory))
                    && !writable_mounts
                        .iter()
                        .any(|(_, existing)| existing == &real)
                {
                    writable_mounts.push((real.clone(), real));
                }
            }
        }
        writable_mounts.sort_by(|(_, a), (_, b)| {
            a.components()
                .count()
                .cmp(&b.components().count())
                .then_with(|| a.cmp(b))
        });
        if writable_mounts.len() > MOST_WRITABLE {
            return Err(io::Error::other(format!(
                "a sealed test preserves more than {MOST_WRITABLE} writable output paths below Git state"
            )));
        }
        let state = planned_state
            .into_iter()
            .map(Emptied::into_cstrings)
            .collect::<io::Result<_>>()?;
        let marker = marker_path.as_deref().map(path_cstring).transpose()?;
        let writable = writable_mounts
            .iter()
            .map(|(source, target)| Ok((path_cstring(source)?, path_cstring(target)?)))
            .collect::<io::Result<_>>()?;
        Ok(Self {
            directories: directories
                .iter()
                .map(|path| path_cstring(path))
                .collect::<io::Result<_>>()?,
            marker,
            state,
            lease: lease
                .iter()
                .map(|path| path_cstring(path))
                .collect::<io::Result<_>>()?,
            writable,
        })
    }

    /// Runs before any kept checkout is cloned, with no allocations after fork.
    pub(super) unsafe fn mount(&self) -> io::Result<()> {
        unsafe {
            // Clone narrowly validated writable output directories before Git
            // storage and nested state are emptied or marked read-only, so
            // each keeps the write access the outer namespace granted it.
            let mut writable = [-1; MOST_WRITABLE];
            for (slot, (source, _)) in writable.iter_mut().zip(&self.writable) {
                match clone_tree(source) {
                    Ok(tree) => *slot = tree,
                    Err(error) => {
                        for open in writable {
                            if open >= 0 {
                                libc::close(open);
                            }
                        }
                        return Err(error);
                    }
                }
            }
            let result = (|| -> io::Result<()> {
                for state in &self.state {
                    let mut kept = [-1; MOST_KEPT];
                    for (slot, (source, _)) in kept.iter_mut().zip(&state.bindings) {
                        *slot = clone_tree(source)?;
                    }
                    empty(&state.directory, state.options)?;
                    for directory in &state.directories {
                        make_directory(directory, 0o755)?;
                    }
                    for file in &state.files {
                        create_file(file)?;
                    }
                    for (tree, (_, target)) in kept.iter().zip(&state.bindings) {
                        attach_tree(*tree, target)?;
                    }
                    read_only(&state.directory)?;
                }
                // Protect the parent too: an absent seeddesk directory cannot be
                // created in the real Git storage, and commondir cannot be edited.
                for directory in &self.directories {
                    read_only(directory)?;
                }
                // A linked checkout's regular gitdir file lies outside its Git
                // directories. Protect its contents and its own mountpoint too,
                // including writes through a symlink to that regular file.
                if let Some(marker) = &self.marker {
                    read_only(marker)?;
                }
                // The lease may lie outside Git (a run's own directory), or be rebound on
                // its own after the account's home is emptied. Only reading it is
                // needed to check its kernel lock and token.
                for lease in &self.lease {
                    read_only(lease)?;
                }
                // Re-attach validated writable output subtrees after every Git
                // storage and state directory has been recursively marked read-only.
                for (slot, (_, target)) in writable.iter_mut().zip(&self.writable) {
                    let tree = *slot;
                    *slot = -1;
                    attach_tree(tree, target)?;
                }
                Ok(())
            })();
            for open in writable {
                if open >= 0 {
                    libc::close(open);
                }
            }
            result
        }
    }
}

/// Resolve Git's on-disk indirection without inheriting any GIT_* overrides.
/// Missing storage is already unreachable, as in a second seal inside a
/// linked worktree whose common directory the first seal's empty home hid.
fn git_directories(checkout: &Path) -> io::Result<Vec<PathBuf>> {
    let marker = checkout.join(".git");
    let metadata = match std::fs::metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let directory = if metadata.is_dir() {
        marker
    } else {
        let contents = std::fs::read(&marker)?;
        let path = contents
            .strip_prefix(b"gitdir: ")
            .ok_or_else(|| io::Error::other("the checkout's .git file has no gitdir"))?;
        checkout.join(git_path(path)?)
    };
    let Some(directory) = existing_directory(&directory)? else {
        return Ok(Vec::new());
    };
    let mut directories = vec![directory.clone()];
    match std::fs::read(directory.join("commondir")) {
        Ok(contents) => {
            if let Some(common) = existing_directory(&directory.join(git_path(&contents)?))? {
                if common != directory {
                    directories.push(common);
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(directories)
}

fn git_path(contents: &[u8]) -> io::Result<&Path> {
    let contents = contents.strip_suffix(b"\n").unwrap_or(contents);
    let contents = contents.strip_suffix(b"\r").unwrap_or(contents);
    if contents.is_empty() || contents.contains(&0) {
        return Err(io::Error::other(
            "Git indirection names an empty or invalid path",
        ));
    }
    Ok(Path::new(OsStr::from_bytes(contents)))
}

fn existing_directory(path: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => path.canonicalize().map(Some),
        Ok(_) => Err(io::Error::other(format!(
            "{} is not a directory",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Clone rather than changing the inherited mount; include submounts, whose
/// write access a plain MS_REMOUNT of the root would leave intact.
unsafe fn read_only(path: &CStr) -> io::Result<()> {
    // linux/mount.h, struct mount_attr (MOUNT_ATTR_SIZE_VER0).
    #[repr(C)]
    struct Attributes {
        set: u64,
        clear: u64,
        propagation: u64,
        user_namespace: u64,
    }
    let attributes = Attributes {
        set: 1, // MOUNT_ATTR_RDONLY
        clear: 0,
        propagation: 0,
        user_namespace: 0,
    };
    unsafe {
        let tree = clone_tree(path)?;
        let result = libc::syscall(
            libc::SYS_mount_setattr,
            tree,
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | libc::AT_RECURSIVE,
            &attributes as *const Attributes,
            std::mem::size_of::<Attributes>(),
        );
        if result < 0 {
            let error = io::Error::last_os_error();
            libc::close(tree);
            return Err(error);
        }
        attach_tree(tree, path)
    }
}

#[cfg(test)]
mod tests;

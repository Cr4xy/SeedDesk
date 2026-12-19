//! The current account controller removes its own installation, never as root.
//! Root maintenance delegates here after dropping every credential and descriptor.
use super::{confirm, same_filesystem, Options, Root};
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    io::{self, IsTerminal, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
struct Row {
    path: PathBuf,
    device: u64,
    inode: u64,
    empty_only: bool,
}

fn present(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn inspect_at(parent: &File, name: &std::ffi::OsStr, uid: u32, budget: &mut usize) -> Result<()> {
    inspect_below(parent, name, uid, budget, 64, false)
}

fn inspect_below(
    parent: &File,
    name: &std::ffi::OsStr,
    uid: u32,
    budget: &mut usize,
    depth: usize,
    writable: bool,
) -> Result<()> {
    ensure!(
        *budget > 0,
        "account removal inventory exceeds its inspection limit"
    );
    ensure!(depth > 0, "account removal tree exceeds its depth limit");
    *budget -= 1;
    let name = std::ffi::CString::new(name.as_bytes())?;
    let mut metadata: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: retained directory and leaf; the leaf's target is never followed.
    ensure!(
        unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                name.as_ptr(),
                &mut metadata,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0,
        "account removal entry disappeared or cannot be inspected"
    );
    ensure!(
        metadata.st_uid == uid,
        "keep an account runtime entry owned by another user"
    );
    if metadata.st_mode & libc::S_IFMT == libc::S_IFDIR {
        let directory = open_at(parent, &name)?;
        let opened = directory.metadata()?;
        ensure!(
            opened.dev() == metadata.st_dev && opened.ino() == metadata.st_ino,
            "account directory changed while being inspected"
        );
        ensure!(
            same_filesystem(parent, &directory)?,
            "keep mounted account subtree; unmount it before uninstalling"
        );
        if writable && opened.mode() & 0o700 != 0o700 {
            // Frozen bundles intentionally have read-only directories. Repair
            // only the selected, owned directory through its pinned descriptor;
            // never chmod a pathname or follow a leaf link into personal data.
            directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
        // descriptor-path: in-process lists this process's own pinned directory
        for child in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))? {
            inspect_below(
                &directory,
                &child?.file_name(),
                uid,
                budget,
                depth - 1,
                writable,
            )?;
        }
    }
    Ok(())
}

fn open_at(parent: &File, name: &std::ffi::CStr) -> Result<File> {
    use std::os::fd::FromRawFd;
    // SAFETY: live directory and NUL-terminated leaf, owned on success.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    ensure!(
        fd >= 0,
        "cannot open account removal directory without following links: {}",
        io::Error::last_os_error()
    );
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn parent(path: &Path) -> Result<File> {
    Root {
        path: Path::new("/"),
        owner: |_| false,
    }
    .directory(
        path.parent()
            .context("account path has no parent")?
            .to_str()
            .context("non-UTF-8 account parent")?,
    )?
    .context("account removal parent disappeared")
}

fn add(rows: &mut Vec<Row>, path: PathBuf, empty_only: bool, uid: u32) -> Result<()> {
    let Some(metadata) = present(&path)? else {
        return Ok(());
    };
    ensure!(
        metadata.uid() == uid,
        "keep {}: owned by another user",
        path.display()
    );
    let directory = parent(&path)?;
    if empty_only {
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "keep {}: parent is not a directory",
            path.display()
        );
        let name = std::ffi::CString::new(
            path.file_name()
                .context("account parent has no name")?
                .as_bytes(),
        )?;
        ensure!(
            same_filesystem(&directory, &open_at(&directory, &name)?)?,
            "keep mounted account parent {}",
            path.display()
        );
    } else {
        inspect_at(
            &directory,
            path.file_name().context("account path has no name")?,
            uid,
            &mut 100_000,
        )?;
    }
    rows.push(Row {
        path,
        device: metadata.dev(),
        inode: metadata.ino(),
        empty_only,
    });
    Ok(())
}

fn prefixed(rows: &mut Vec<Row>, directory: &Path, prefixes: &[&str], uid: u32) -> Result<()> {
    let Some(metadata) = present(directory)? else {
        return Ok(());
    };
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink() && metadata.uid() == uid,
        "account inventory parent {} is not an owned directory",
        directory.display()
    );
    let pinned = Root {
        path: Path::new("/"),
        owner: |_| false,
    }
    .directory(directory.to_str().context("non-UTF-8 account path")?)?
    .context("account inventory parent disappeared")?;
    // descriptor-path: in-process lists this process's own pinned directory
    for entry in fs::read_dir(format!("/proc/self/fd/{}", pinned.as_raw_fd()))? {
        let name = entry?.file_name();
        if name
            .to_str()
            .is_some_and(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
        {
            add(rows, directory.join(name), false, uid)?;
        }
    }
    Ok(())
}

fn plan(home: &Path, sockets: &Path, options: &Options, uid: u32) -> Result<Vec<Row>> {
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    let state = home.join(".local/state/seeddesk");
    let mut rows = Vec::new();
    add(&mut rows, state.join("session-program"), false, uid)?;
    prefixed(&mut rows, &state, &[".session-program-"], uid)?;
    if options.disable {
        return Ok(rows);
    }
    for name in [
        "artifact",
        "artifact-previous",
        "installations",
        "loaded-build.json",
        "suppress-ready-record.json",
        "staged",
        "root-helpers/spawner",
        "install.lock",
        "data-import.lock",
        "socket-directory.lock",
        "socket-directory-v1.json",
        "login-build-notice-v1",
        "data/legacy-import-v1.json",
        "data/state/login-checkout",
    ] {
        add(&mut rows, runtime.join(name), false, uid)?;
    }
    add(
        &mut rows,
        runtime.join(seeddesk::locations::RUNTIME_LAYOUT_RECEIPT_NAME),
        false,
        uid,
    )?;
    prefixed(&mut rows, &runtime, &[".install-"], uid)?;
    if options.purge {
        // Every path the broker makes beside the desktop store belongs here and
        // in `scripts/user_footprint.py`'s FOOTPRINT; `make tree-check` holds
        // both lists to the broker (`scripts/desktop_neighbour_check.py`).
        for name in [
            "session-provenance/ledger-v1.json",
            "data/state/desktop.json",
            "data/state/user-applications",
            "data/state/clipboard-history",
            "data/state/clipboard-spool",
            "data/reports",
            "data/crash-reports",
            "data/performance",
            "data/application-crashes",
        ] {
            add(&mut rows, runtime.join(name), false, uid)?;
        }
    }
    add(&mut rows, sockets.to_path_buf(), false, uid)?;
    if let Some(directory) = sockets.parent() {
        prefixed(&mut rows, directory, &["seeddesk.legacy-"], uid)?;
    }
    // Empty ancestors only. Unknown files, incomplete data imports, recovered
    // conflicts, application documents and repository clones always survive.
    for path in [
        runtime.join("root-helpers"),
        runtime.join("session-provenance"),
        runtime.join("data/state"),
        runtime.join("data"),
        runtime.clone(),
        runtime
            .parent()
            .context("runtime has no parent")?
            .to_path_buf(),
        state,
    ] {
        add(&mut rows, path, true, uid)?;
    }
    rows.sort_by(|a, b| {
        let phase = |row: &Row| {
            if row.empty_only {
                3
            } else if ["install.lock", "data-import.lock"]
                .iter()
                .any(|name| row.path == runtime.join(name))
            {
                2
            } else if row.path == runtime.join("artifact") {
                1
            } else {
                0
            }
        };
        phase(a)
            .cmp(&phase(b))
            .then_with(|| {
                b.path
                    .components()
                    .count()
                    .cmp(&a.path.components().count())
            })
            .then(a.path.cmp(&b.path))
    });
    Ok(rows)
}

fn apply(rows: &[Row], uid: u32, output: &mut impl Write) -> Result<()> {
    for row in rows {
        let directory = parent(&row.path)?;
        let name = row.path.file_name().context("account path has no name")?;
        let metadata =
            present(&row.path)?.context("account path disappeared after confirmation")?;
        ensure!(
            metadata.dev() == row.device && metadata.ino() == row.inode && metadata.uid() == uid,
            "{} changed after confirmation; its replacement was kept",
            row.path.display()
        );
        if row.empty_only {
            let name = std::ffi::CString::new(name.as_bytes())?;
            let pinned = open_at(&directory, &name)?;
            ensure!(
                same_filesystem(&directory, &pinned)?,
                "keep mounted account parent {}",
                row.path.display()
            );
            // SAFETY: unlink the observed empty directory only, never its contents.
            if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) }
                != 0
            {
                let error = io::Error::last_os_error();
                if matches!(error.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) {
                    writeln!(
                        output,
                        "Kept {}: retained or unknown files remain",
                        row.path.display()
                    )?;
                    continue;
                }
                return Err(error).context("remove empty account runtime parent");
            }
        } else {
            inspect_at(&directory, name, uid, &mut 100_000)?;
            inspect_below(&directory, name, uid, &mut 100_000, 64, true)?;
            let mut removed = Vec::new();
            super::remove_at(
                &directory,
                name,
                row.path.to_str().context("non-UTF-8 account path")?,
                &mut removed,
            )?;
        }
        writeln!(output, "Removed {}", row.path.display())?;
    }
    Ok(())
}

pub(crate) fn account_credentials() -> Result<u32> {
    let mut user = [0; 3];
    let mut group = [0; 3];
    let [real_user, effective_user, saved_user] = &mut user;
    let [real_group, effective_group, saved_group] = &mut group;
    // SAFETY: getresuid/getresgid fill the three live, distinct ID pointers.
    ensure!(
        unsafe { libc::getresuid(real_user, effective_user, saved_user) } == 0
            && unsafe { libc::getresgid(real_group, effective_group, saved_group) } == 0,
        "cannot verify account removal credentials"
    );
    let status = fs::read_to_string("/proc/self/status")?;
    require_account_credentials(user, group, &status)?;
    Ok(user[0])
}

fn require_account_credentials(user: [u32; 3], group: [u32; 3], status: &str) -> Result<()> {
    ensure!(
        user[0] != 0
            && user.iter().all(|id| *id == user[0])
            && group.iter().all(|id| *id == group[0]),
        "account uninstall must have no real, effective or saved root credentials"
    );
    for name in ["CapInh:", "CapPrm:", "CapEff:", "CapAmb:"] {
        let value = status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .context("cannot verify the account capability drop")?;
        ensure!(
            u64::from_str_radix(value.trim(), 16)? == 0,
            "account uninstall must have no retained capabilities"
        );
    }
    Ok(())
}

const MAX_INSTALLATIONS_ENTRIES: usize = 256;

fn acquire_existing_lock_at(
    directory: &File,
    name: &std::ffi::CStr,
    uid: u32,
    contended_message: &str,
) -> Result<Option<seeddesk::lock_diagnostics::HeldFlock>> {
    use std::os::fd::FromRawFd;
    // SAFETY: live pinned directory and NUL-terminated leaf; never creates files
    // and never follows symlinks or blocks on FIFOs.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(error).with_context(|| {
            format!(
                "open account lock {} without following links",
                name.to_string_lossy()
            )
        });
    }
    // SAFETY: newly returned owned file descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == uid
            && metadata.nlink() == 1
            && (metadata.mode() & 0o077) == 0,
        "unsafe account lock {}",
        name.to_string_lossy()
    );
    ensure!(
        same_filesystem(directory, &file)?,
        "unsafe mounted account lock {}",
        name.to_string_lossy()
    );
    let held = seeddesk::lock_diagnostics::HeldFlock::acquire(
        file,
        seeddesk::lock_diagnostics::LockMode::Exclusive,
        true,
        seeddesk::lock_diagnostics::CrossProcessLockPurpose::LauncherUninstall,
    )?
    .map_err(|_| anyhow::anyhow!("{contended_message}"))?;

    // Re-verify link identity, link count, ownership, mode, and mount identity
    // under the lock BEFORE publish_lock_context truncates and rewrites it.
    let mut after_stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: pinned directory fd and NUL-terminated leaf; never follows symlinks.
    ensure!(
        unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                &mut after_stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0,
        "account lock {} disappeared before publishing context",
        name.to_string_lossy()
    );
    let after_fd = held.file().metadata()?;
    ensure!(
        after_fd.is_file()
            && after_fd.dev() == after_stat.st_dev
            && after_fd.ino() == after_stat.st_ino
            && after_fd.uid() == uid
            && after_fd.nlink() == 1
            && (after_fd.mode() & 0o077) == 0,
        "account lock {} changed while acquiring uninstall lock",
        name.to_string_lossy()
    );
    ensure!(
        same_filesystem(directory, held.file())?,
        "account lock {} crossed a mount while acquiring uninstall lock",
        name.to_string_lossy()
    );
    seeddesk::lock_diagnostics::publish_lock_context(
        held.file(),
        seeddesk::lock_diagnostics::CrossProcessLockPurpose::LauncherUninstall,
        seeddesk::lock_diagnostics::LockMode::Exclusive,
        seeddesk::lock_diagnostics::LockProvenance::ExclusiveAcquisition,
    )?;
    Ok(Some(held))
}

fn acquire_runtime_locks(
    runtime: &Path,
    uid: u32,
    removing_runtime: bool,
    locks: &mut Vec<seeddesk::lock_diagnostics::HeldFlock>,
) -> Result<()> {
    acquire_runtime_locks_with_mount_check(runtime, uid, removing_runtime, locks, same_filesystem)
}

fn acquire_runtime_locks_with_mount_check<F>(
    runtime: &Path,
    uid: u32,
    removing_runtime: bool,
    locks: &mut Vec<seeddesk::lock_diagnostics::HeldFlock>,
    same_fs: F,
) -> Result<()>
where
    F: Fn(&File, &File) -> Result<bool>,
{
    let Some(runtime_parent) = Root {
        path: Path::new("/"),
        owner: |_| false,
    }
    .directory(
        runtime
            .parent()
            .context("account runtime has no parent")?
            .to_str()
            .context("non-UTF-8 account runtime parent")?,
    )?
    else {
        return Ok(());
    };
    let runtime_name = std::ffi::CString::new(
        runtime
            .file_name()
            .context("account runtime has no name")?
            .as_bytes(),
    )?;
    let mut runtime_meta: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: pinned runtime_parent fd and NUL-terminated leaf; never follows symlinks.
    if unsafe {
        libc::fstatat(
            runtime_parent.as_raw_fd(),
            runtime_name.as_ptr(),
            &mut runtime_meta,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(error).with_context(|| format!("inspect {}", runtime.display()));
    }
    ensure!(
        runtime_meta.st_uid == uid,
        "keep {}: owned by another user",
        runtime.display()
    );
    if runtime_meta.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Ok(());
    }
    let runtime_dir = open_at(&runtime_parent, &runtime_name)?;
    let opened_runtime = runtime_dir.metadata()?;
    ensure!(
        opened_runtime.dev() == runtime_meta.st_dev
            && opened_runtime.ino() == runtime_meta.st_ino
            && opened_runtime.uid() == uid,
        "account runtime directory changed while acquiring uninstall locks"
    );
    if removing_runtime {
        ensure!(
            same_fs(&runtime_parent, &runtime_dir)?,
            "keep mounted account subtree; unmount it before uninstalling"
        );
    }

    for name in [c"install.lock", c"data-import.lock"] {
        if let Some(held) = acquire_existing_lock_at(
            &runtime_dir,
            name,
            uid,
            "an account installation or data import is active; wait and retry",
        )? {
            locks.push(held);
        }
    }

    if removing_runtime {
        acquire_saved_build_locks_in(&runtime_dir, runtime, uid, locks)?;
    }
    Ok(())
}

fn acquire_saved_build_locks_in(
    runtime_dir: &File,
    runtime: &Path,
    uid: u32,
    locks: &mut Vec<seeddesk::lock_diagnostics::HeldFlock>,
) -> Result<()> {
    let installations_path = runtime.join("installations");
    let mut meta: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: pinned runtime_dir fd and NUL-terminated leaf; never follows symlinks.
    if unsafe {
        libc::fstatat(
            runtime_dir.as_raw_fd(),
            c"installations".as_ptr(),
            &mut meta,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(error).with_context(|| format!("inspect {}", installations_path.display()));
    }
    ensure!(
        meta.st_uid == uid,
        "keep {}: owned by another user",
        installations_path.display()
    );
    // Only descend when `installations` is a real directory; a leaf symlink is
    // unlinked without following by `plan`/`apply`.
    if meta.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Ok(());
    }
    let installations_dir = open_at(runtime_dir, c"installations")?;
    let opened_meta = installations_dir.metadata()?;
    ensure!(
        opened_meta.dev() == meta.st_dev
            && opened_meta.ino() == meta.st_ino
            && opened_meta.uid() == uid,
        "saved-builds directory changed while acquiring uninstall locks"
    );
    ensure!(
        same_filesystem(runtime_dir, &installations_dir)?,
        "keep mounted account subtree; unmount it before uninstalling"
    );

    if let Some(held) = acquire_existing_lock_at(
        &installations_dir,
        c"installations.lock",
        uid,
        "a saved-build operation is active; wait and retry",
    )? {
        locks.push(held);
    }

    // Probe every direct real-directory entry's `.load.lock` without creating
    // files, refusing uninstall if an active `seeddesk-saved-build load` (e.g., paused
    // at a PolicyKit prompt outside a SeedDesk login) holds any saved-build lock.
    let mut entry_names = Vec::new();
    // descriptor-path: in-process lists this process's own pinned directory
    for entry in fs::read_dir(format!("/proc/self/fd/{}", installations_dir.as_raw_fd()))? {
        ensure!(
            entry_names.len() < MAX_INSTALLATIONS_ENTRIES,
            "saved-builds directory exceeds its entry inspection limit"
        );
        entry_names.push(entry?.file_name());
    }
    entry_names.sort();
    for name in entry_names {
        let c_name = std::ffi::CString::new(name.as_bytes())?;
        let mut child_stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: pinned directory fd and NUL-terminated child name; never follows symlinks.
        if unsafe {
            libc::fstatat(
                installations_dir.as_raw_fd(),
                c_name.as_ptr(),
                &mut child_stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error()).with_context(|| {
                format!(
                    "inspect saved-build entry {} while acquiring uninstall locks",
                    name.to_string_lossy()
                )
            });
        }
        if child_stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
            continue;
        }
        ensure!(
            child_stat.st_uid == uid,
            "keep an account runtime entry owned by another user"
        );
        let child_dir = open_at(&installations_dir, &c_name)?;
        let child_meta = child_dir.metadata()?;
        ensure!(
            child_meta.dev() == child_stat.st_dev
                && child_meta.ino() == child_stat.st_ino
                && child_meta.uid() == uid,
            "saved-build entry changed while acquiring uninstall locks"
        );
        ensure!(
            same_filesystem(&installations_dir, &child_dir)?,
            "keep mounted account subtree; unmount it before uninstalling"
        );
        let msg = format!(
            "a saved-build load is active for {}; finish or cancel it and retry",
            name.to_string_lossy()
        );
        if let Some(held) = acquire_existing_lock_at(&child_dir, c".load.lock", uid, &msg)? {
            locks.push(held);
        }
    }
    Ok(())
}

pub(crate) fn run(options: &Options) -> Result<()> {
    let uid = account_credentials()?;
    ensure!(
        std::env::var_os("SEEDDESK_MUTATOR_CHAT_ID").is_none(),
        "uninstall cannot run inside a Mutator chat; stop SeedDesk and use the host session"
    );
    let identity = seeddesk::authentication::identity::by_uid(uid)?;
    let layout = seeddesk::locations::RuntimeLocations::for_account(uid, &identity.home)?;
    let controller = layout.resolve(seeddesk::locations::TRUSTED_CONTROLLER_PATH);
    seeddesk::runtime_trust::verify_entry(
        &layout,
        &controller,
        seeddesk::runtime_trust::RuntimeEntry::Executable,
    )?;
    let installed = fs::symlink_metadata(&controller)?;
    let running = fs::metadata("/proc/self/exe")?;
    ensure!(
        installed.dev() == running.dev() && installed.ino() == running.ino(),
        "invoke the current account controller {} uninstall-account",
        controller.display()
    );
    ensure!(
        !super::running_logins(&mut super::SystemHost)?,
        "Stop SeedDesk before account uninstall; uninstall never stops a login"
    );
    let rows = plan(&identity.home, layout.runtime_directory(), options, uid)?;
    let mut output = io::stdout().lock();
    writeln!(output, "SeedDesk account uninstall plan (UID {uid}):")?;
    for row in &rows {
        writeln!(
            output,
            "  {} {}",
            if row.empty_only {
                "Remove if empty"
            } else {
                "Remove"
            },
            row.path.display()
        )?;
    }
    writeln!(output, "  Keep application documents, repository clones, recovery copies and unknown files. Desktop state, clipboard history and diagnostic history {}.", if options.purge { "are explicitly selected for removal" } else { "are retained" })?;
    if options.dry_run {
        return Ok(());
    }
    confirm(
        options,
        io::stdin().is_terminal(),
        &mut io::stdin().lock(),
        &mut output,
    )?;
    // Installation, data-import, and saved-build operations cannot overlap this removal.
    let mut locks = Vec::new();
    acquire_runtime_locks(layout.private_root(), uid, !options.disable, &mut locks)?;
    ensure!(
        !super::running_logins(&mut super::SystemHost)?,
        "a SeedDesk login opened after confirmation; nothing was removed"
    );
    ensure!(
        rows == plan(&identity.home, layout.runtime_directory(), options, uid)?,
        "account uninstall plan changed after confirmation; nothing was removed"
    );
    apply(&rows, uid, &mut output)
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;

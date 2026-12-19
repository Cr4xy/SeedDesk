//! Files only the person's own account may read: the configuration, its
//! folder, the credentials and the status.
//!
//! A repository's address can carry a sign-in, and what Git said about it can
//! repeat the address, so none of these files is left for another account on
//! the machine to read. Each is replaced whole like any other, staged
//! owner-only before a byte is written; a copy left readable to others is
//! narrowed the next time it is written.

use std::{
    fs, io,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub const PRIVATE_FILE_MODE: u32 = 0o600;

pub const PRIVATE_DIRECTORY_MODE: u32 = 0o700;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Narrowing {
    /// Nobody but its owner could use it already.
    Private,
    Narrowed,
    Missing,
    /// It is a link, so what it names is the person's to look after and is
    /// left as it is.
    Link,
    /// It is not a file or folder of this account's, and is left as it is.
    Foreign,
}

impl Narrowing {
    pub fn left_alone(self) -> bool {
        matches!(self, Self::Link | Self::Foreign)
    }
}

/// Make the folder at `path`, and any missing parent, with a new folder
/// readable only by its owner; an existing one loses what others may do in
/// it, unless it is a link.
pub fn private_directory(path: &Path) -> io::Result<Narrowing> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    match fs::DirBuilder::new()
        .mode(PRIVATE_DIRECTORY_MODE)
        .create(path)
    {
        Ok(()) => Ok(Narrowing::Private),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => owner_only(path),
        Err(error) => Err(error),
    }
}

/// Strip group/other permissions if owned by this account and not a link.
/// Changes permissions via a descriptor opened without following links so a swapped-in link is
/// never followed.
pub fn owner_only(path: &Path) -> io::Result<Narrowing> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Narrowing::Missing),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        return Ok(Narrowing::Link);
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Ok(Narrowing::Foreign);
    }
    let opened = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(opened) => opened,
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Ok(Narrowing::Link),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Narrowing::Missing),
        Err(error) => return Err(error),
    };
    let metadata = opened.metadata()?;
    // SAFETY: geteuid only reads this process's credentials.
    let account = unsafe { libc::geteuid() };
    if metadata.uid() != account || (!metadata.is_file() && !metadata.is_dir()) {
        return Ok(Narrowing::Foreign);
    }
    let mode = metadata.permissions().mode() & 0o7777;
    if mode & 0o077 == 0 {
        return Ok(Narrowing::Private);
    }
    opened.set_permissions(fs::Permissions::from_mode(mode & !0o077))?;
    Ok(Narrowing::Narrowed)
}

/// Stage an owner-only atomic replacement: nothing is written before permissions are narrowed, and
/// the parent folder stays as is.
/// If path is a link, replacement happens at its target and keeps the target's permissions.
pub fn stage(path: &Path) -> io::Result<seeddesk_atomic_file::Replacing> {
    // An existing file keeps its permissions through a replacement, so it is
    // narrowed first; a new file is staged with what the umask gives.
    owner_only(path)?;
    let replacing = seeddesk_atomic_file::Replacing::create(path)?;
    replacing
        .file()
        .set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    Ok(replacing)
}

/// Replace the file at `path` whole with `bytes`, as [`stage`] does. `synced`
/// makes it durable, with every folder above it, before it answers.
pub fn replace(path: &Path, bytes: &[u8], synced: bool) -> io::Result<()> {
    let mut replacing = stage(path)?;
    replacing.write_all(bytes)?;
    if synced {
        replacing.commit_synced_with_ancestors()
    } else {
        replacing.commit()
    }
}

/// Atomically replaces path via an O_EXCL|O_NOFOLLOW owner-only staging file and rename, never
/// following symlinks or keeping old permissions.
pub fn replace_secret(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let leaf = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a secret file needs a name"))?;
    let (staged, mut file) = loop {
        let mut name = std::ffi::OsString::from(".");
        name.push(leaf);
        name.push(format!(
            ".{}-{}.new",
            std::process::id(),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let staged = directory.join(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_FILE_MODE)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&staged)
        {
            Ok(file) => break (staged, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let written = (|| {
        // The umask only ever takes bits away; the file has exactly these.
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        file.write_all(bytes)?;
        seeddesk_atomic_file::sync_file(&file, &staged)?;
        drop(file);
        fs::rename(&staged, path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    seeddesk_atomic_file::sync_directory_with_ancestors(directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_new_file_and_folder_are_owner_only_and_earlier_open_copies_are_narrowed() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("config/seeddesk");
        let file = folder.join("list.json");
        private_directory(&folder).unwrap();
        replace(&file, b"one", true).unwrap();
        assert_eq!(mode(&folder), PRIVATE_DIRECTORY_MODE);
        assert_eq!(mode(&file), PRIVATE_FILE_MODE);
        assert_eq!(fs::read(&file).unwrap(), b"one");

        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        private_directory(&folder).unwrap();
        replace(&file, b"two", false).unwrap();
        assert_eq!(mode(&folder), PRIVATE_DIRECTORY_MODE);
        assert_eq!(mode(&file), PRIVATE_FILE_MODE);
        assert_eq!(fs::read(&file).unwrap(), b"two");

        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        owner_only(&file).unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(
            owner_only(&home.path().join("missing")).unwrap(),
            Narrowing::Missing
        );
    }

    #[test]
    fn a_linked_folder_or_file_keeps_its_permissions_and_a_secret_never_goes_through_a_link() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = home.path().join("dotfiles");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o755)).unwrap();
        let folder = home.path().join("seeddesk");
        std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
        assert_eq!(private_directory(&folder).unwrap(), Narrowing::Link);
        assert_eq!(mode(&elsewhere), 0o755, "a linked folder is the person's");
        replace_secret(&folder.join("secrets.json"), b"secret").unwrap();
        assert_eq!(mode(&elsewhere.join("secrets.json")), PRIVATE_FILE_MODE);

        let target = elsewhere.join("list.json");
        seeddesk_atomic_file::write(&target, "kept").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let linked = home.path().join("list.json");
        std::os::unix::fs::symlink(&target, &linked).unwrap();
        assert_eq!(owner_only(&linked).unwrap(), Narrowing::Link);
        assert!(Narrowing::Link.left_alone());
        assert_eq!(mode(&target), 0o644, "a linked file is the person's");
        replace(&linked, b"listed", false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"listed");
        assert_eq!(
            mode(&target),
            0o644,
            "replacing keeps the linked file's permissions"
        );

        let secret = home.path().join("credentials.json");
        std::os::unix::fs::symlink(&target, &secret).unwrap();
        replace_secret(&secret, b"secret").unwrap();
        assert_eq!(
            fs::read(&target).unwrap(),
            b"listed",
            "nothing went through the link"
        );
        let made = fs::symlink_metadata(&secret).unwrap();
        assert!(made.is_file());
        assert_eq!(made.permissions().mode() & 0o777, PRIVATE_FILE_MODE);
        assert_eq!(fs::read(&secret).unwrap(), b"secret");
    }
}

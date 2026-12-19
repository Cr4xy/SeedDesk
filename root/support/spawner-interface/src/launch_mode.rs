//! One descriptor-checked host authority shared by the runtime and fixed opener.
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
};

pub const MISSING_RECORD_GUIDANCE: &str =
    "On a new installation, run sudo make run-fast to finish fixed host setup and account launch.";

pub const MODE: &str = "/var/lib/seeddesk/broker-launch-mode-v1";
const NOFOLLOW: i32 = 0o400000;
const DIRECTORY: i32 = 0o200000;
const NONBLOCK: i32 = 0o4000;
const CLOEXEC: i32 = 0o2000000;
const PATH: i32 = 0o10000000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    Missing,
    Account,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
fn descriptor_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

pub fn protected_parent(path: &Path, owner: fn(u32) -> bool) -> io::Result<Option<File>> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("host launch record has no parent"))?;
    if !parent.is_absolute() {
        return Err(invalid("host launch record must be absolute"));
    }
    // The account can search the private root and artifact directories without
    // listing them. O_PATH holds that exact directory without requiring read
    // permission; every child and its metadata are still checked by descriptor.
    let directory_flags = PATH | NOFOLLOW | DIRECTORY | CLOEXEC;
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(directory_flags)
        .open("/")?;
    let components: Vec<_> = parent.components().skip(1).collect();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            return Err(invalid("unsafe host record component"));
        };
        let child = match OpenOptions::new()
            .read(true)
            .custom_flags(directory_flags)
            .open(descriptor_path(&directory).join(name))
        {
            Ok(child) => child,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let metadata = child.metadata()?;
        // Sticky ancestors are only encountered by descriptor-safe test trees.
        let sticky =
            metadata.uid() == 0 && metadata.mode() & 0o1000 != 0 && index + 1 < components.len();
        if !metadata.is_dir()
            || (!owner(metadata.uid()) && metadata.uid() != 0)
            || (metadata.mode() & 0o022 != 0 && !sticky)
        {
            return Err(invalid("host launch record ancestry is not protected"));
        }
        directory = child;
    }
    Ok(Some(directory))
}

/// Publishers need a readable descriptor for fsync. Reopen only the held
/// kernel descriptor, never the original pathname or an account-owned entry.
pub fn writable_parent(path: &Path, owner: fn(u32) -> bool) -> io::Result<Option<File>> {
    protected_parent(path, owner)?
        .map(|parent| File::open(descriptor_path(&parent)))
        .transpose()
}

pub fn read_record(path: &Path, owner: fn(u32) -> bool) -> io::Result<Option<Vec<u8>>> {
    let Some(parent) = protected_parent(path, owner)? else {
        return Ok(None);
    };
    let name = path
        .file_name()
        .ok_or_else(|| invalid("host launch record has no name"))?;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(NOFOLLOW | CLOEXEC | NONBLOCK)
        .open(descriptor_path(&parent).join(name))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || !owner(metadata.uid())
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != 0o644
        || metadata.len() > 32
    {
        return Err(invalid(
            "host launch record must be a protected regular file at mode 0644",
        ));
    }
    let mut bytes = Vec::new();
    file.take(33).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}
pub fn parse(bytes: &[u8]) -> io::Result<LaunchMode> {
    match bytes {
        b"account-v1\n" => Ok(LaunchMode::Account),
        _ => Err(invalid("host launch record must contain account-v1")),
    }
}
/// Missing authority grants no launch route.
pub fn read_paths(mode: &Path, owner: fn(u32) -> bool) -> io::Result<LaunchMode> {
    Ok(read_record(mode, owner)?
        .map(|bytes| parse(&bytes))
        .transpose()?
        .unwrap_or(LaunchMode::Missing))
}
pub fn read() -> io::Result<LaunchMode> {
    read_paths(Path::new(MODE), |uid| uid == 0)
}

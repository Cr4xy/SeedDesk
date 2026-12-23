//! The file pam_u2f reads an account's security keys from, and the one line
//! of it that holds this account's keys.
//!
//! Given no `authfile` option, pam_u2f reads `$XDG_CONFIG_HOME/Yubico/u2f_keys`,
//! or `~/.config/Yubico/u2f_keys` when the session names no configuration
//! folder. Each line is one account: its user name, then each of its keys
//! after a colon of its own, every key written as `pamu2fcfg` prints it
//! (`keyHandle,publicKey,type,options`). pam_u2f uses the first line that
//! names the account.
//!
//! Settings changes only the lines of the account it runs for, and leaves
//! every other line exactly as it found it. It reads and replaces only a
//! regular file of a size a list of keys can have: a link, a device or
//! anything larger is left alone.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use seeddesk_app_storage::homes::Home;
use sha2::{Digest, Sha256};

/// The most a key file may hold. A line per account with a few keys on each
/// is a few kilobytes; a file larger than this is no list of keys.
pub const MAXIMUM: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Link,
    NotRegular,
    /// The file is larger than [`MAXIMUM`], or is not text.
    NotKeys,
    Unreadable,
    Unwritable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registered {
    Added,
    /// A key with the same key handle was on the line already; the file is
    /// unchanged.
    AlreadyRegistered,
}

/// The key file this session's pam_u2f reads, or nothing for a session that
/// names neither a configuration folder nor a home.
pub fn session_path() -> Option<PathBuf> {
    Home::Config
        .of_session()
        .map(|config| config.join("Yubico").join("u2f_keys"))
}

/// The account's user name, the first field of its line. SeedDesk sets
/// `USER` from the account database for every program it starts.
pub fn session_user() -> Option<String> {
    std::env::var("USER").ok().filter(|user| valid_user(user))
}

/// Whether `user` can name a line of the file: a colon would end the name
/// early, and a space or line break would split the line.
pub fn valid_user(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 256
        && !user
            .chars()
            .any(|c| c == ':' || c.is_whitespace() || c.is_control())
}

fn lines(document: &str) -> impl Iterator<Item = &str> {
    document.split_terminator('\n')
}

fn is_line_of(line: &str, user: &str) -> bool {
    line.split(':').next() == Some(user)
}

/// The part of a key that tells two keys apart: the key handle, before the
/// first comma.
fn key_handle(credential: &str) -> &str {
    credential.split(',').next().unwrap_or(credential)
}

/// One registered key as the page names it: never the credential itself, but a digest of it that
/// stays the same wherever the key stands on the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key(String);

impl Key {
    fn of(credential: &str) -> Self {
        Self(
            Sha256::digest(credential.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect(),
        )
    }

    pub fn identity(&self) -> &str {
        &self.0
    }

    /// The few characters a person tells two keys apart by.
    pub fn code(&self) -> String {
        format!("{}-{}", &self.0[..4], &self.0[4..8])
    }
}

fn joined<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines.map(|line| format!("{line}\n")).collect()
}

/// The keys registered for `user`, as pam_u2f reads them: those on the first
/// line that names the account.
pub fn credentials<'a>(document: &'a str, user: &str) -> Vec<&'a str> {
    lines(document)
        .find(|line| is_line_of(line, user))
        .map(|line| {
            line.split(':')
                .skip(1)
                .filter(|credential| !credential.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn with_credential(document: &str, user: &str, credential: &str) -> Option<String> {
    let handle = key_handle(credential);
    if credentials(document, user)
        .iter()
        .any(|registered| key_handle(registered) == handle)
    {
        return None;
    }
    let mut lines: Vec<String> = lines(document).map(str::to_owned).collect();
    match lines.iter_mut().find(|line| is_line_of(line, user)) {
        Some(line) => {
            let kept = line.trim_end_matches(':').to_owned();
            *line = format!("{kept}:{credential}");
        }
        None => lines.push(format!("{user}:{credential}")),
    }
    Some(joined(lines.iter().map(String::as_str)))
}

/// `document` without the one key `identity` names, or nothing when the account has no such key.
/// The account's last key takes all its lines along, as removing every key does: pam_u2f would
/// otherwise start to read a later one.
fn without_key(document: &str, user: &str, identity: &str) -> Option<String> {
    let registered = credentials(document, user);
    let kept: Vec<&str> = registered
        .iter()
        .copied()
        .filter(|credential| Key::of(credential).identity() != identity)
        .collect();
    if kept.len() == registered.len() {
        return None;
    }
    if kept.is_empty() {
        return Some(without_account(document, user));
    }
    let changed = format!("{user}:{}", kept.join(":"));
    let mut own = true;
    Some(joined(lines(document).map(|line| {
        if is_line_of(line, user) && std::mem::take(&mut own) {
            changed.as_str()
        } else {
            line
        }
    })))
}

pub fn without_account(document: &str, user: &str) -> String {
    joined(lines(document).filter(|line| !is_line_of(line, user)))
}

pub fn read(path: &Path) -> Result<Option<String>, Refusal> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Refusal::Unreadable),
        Ok(metadata) if metadata.file_type().is_symlink() => return Err(Refusal::Link),
        Ok(metadata) if !metadata.is_file() => return Err(Refusal::NotRegular),
        Ok(metadata) if metadata.len() > MAXIMUM => return Err(Refusal::NotKeys),
        Ok(_) => {}
    }
    // Whatever was put at the name since, a link is not followed and a pipe
    // is not waited on.
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            return Err(Refusal::Link)
        }
        Err(_) => return Err(Refusal::Unreadable),
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(Refusal::NotRegular);
    }
    let mut bytes = Vec::new();
    file.take(MAXIMUM + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Refusal::Unreadable)?;
    if bytes.len() as u64 > MAXIMUM {
        return Err(Refusal::NotKeys);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Refusal::NotKeys)
}

/// Replace the key file with `document` in one step, readable and writable
/// by the account alone, making its folders (for the account alone) first.
pub fn write(path: &Path, document: &str) -> Result<(), Refusal> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or(Refusal::Unwritable)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|_| Refusal::Unwritable)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => return Err(Refusal::Link),
        Ok(metadata) if !metadata.is_file() => return Err(Refusal::NotRegular),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(Refusal::Unwritable),
    }
    // The exact entry: a link put at the name meanwhile is replaced, never
    // followed somewhere else.
    let mut replacing =
        seeddesk_atomic_file::Replacing::create_exact(path).map_err(|_| Refusal::Unwritable)?;
    replacing
        .write_all(document.as_bytes())
        .map_err(|_| Refusal::Unwritable)?;
    replacing
        .commit_synced_with_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| Refusal::Unwritable)
}

/// The account's keys, in the order they were registered; a key written twice is one key.
pub fn keys(path: &Path, user: &str) -> Result<Vec<Key>, Refusal> {
    let mut keys = Vec::new();
    for credential in credentials(&read(path)?.unwrap_or_default(), user) {
        let key = Key::of(credential);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

pub fn register(path: &Path, user: &str, credential: &str) -> Result<Registered, Refusal> {
    let document = read(path)?.unwrap_or_default();
    match with_credential(&document, user, credential) {
        Some(changed) => write(path, &changed).map(|()| Registered::Added),
        None => Ok(Registered::AlreadyRegistered),
    }
}

/// Take `user`'s line out of the file at `path`. A file left with no line at
/// all stays, empty.
pub fn remove(path: &Path, user: &str) -> Result<(), Refusal> {
    let Some(document) = read(path)? else {
        return Ok(());
    };
    let kept = without_account(&document, user);
    if kept == document {
        return Ok(());
    }
    write(path, &kept)
}

/// Take the one key `identity` names off `user`'s line. A key that is not there any more is
/// nothing to do.
pub fn remove_key(path: &Path, user: &str, identity: &str) -> Result<(), Refusal> {
    let Some(document) = read(path)? else {
        return Ok(());
    };
    match without_key(&document, user, identity) {
        Some(kept) => write(path, &kept),
        None => Ok(()),
    }
}

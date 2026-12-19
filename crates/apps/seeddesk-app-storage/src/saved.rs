//! Atomic versioned JSON document store (`seeddesk-atomic-file`): injects/strips `FORMAT`'s version
//! key so `Saved` types omit it, backs up unreadable files as `<name>.unreadable[-N]` unless
//! `Format::expendable`, and supports `owner_only` and `synced`. Non-UTF-8 file paths inside
//! documents use `unix_path`.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::homes::Home;

/// How one kind of saved document is written down.
///
/// Built from [`Format::versioned`] or [`Format::unversioned`] and the
/// adjustments below, as a constant:
///
/// ```
/// use seeddesk_app_storage::saved::Format;
///
/// const FORMAT: Format = Format::versioned("schema", 2, 4 * 1024 * 1024).reading_from(1);
/// assert_eq!(FORMAT.newest(), Some(2));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    version: Option<Version>,
    prefix: &'static [u8],
    newline: bool,
    compact: bool,
    owner_only: bool,
    synced: bool,
    expendable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version {
    key: &'static str,
    newest: u32,
    oldest: u32,
}

impl Format {
    /// Indented JSON format writing version `newest` under `key` with no size cap (`_former_limit`
    /// is retained only for source compatibility). Chain `reading_from` for older versions or
    /// `compact` for single-line output.
    #[must_use]
    pub const fn versioned(key: &'static str, newest: u32, _former_limit: u64) -> Self {
        Self {
            version: Some(Version {
                key,
                newest,
                oldest: newest,
            }),
            prefix: b"",
            newline: false,
            compact: false,
            owner_only: false,
            synced: false,
            expendable: false,
        }
    }

    /// Format for legacy unversioned documents: neither writes nor expects a version key (other
    /// `Format` options still apply; `_former_limit` is ignored).
    #[must_use]
    pub const fn unversioned(_former_limit: u64) -> Self {
        Self {
            version: None,
            prefix: b"",
            newline: false,
            compact: false,
            owner_only: false,
            synced: false,
            expendable: false,
        }
    }

    #[must_use]
    pub const fn reading_from(self, oldest: u32) -> Self {
        let Some(version) = self.version else {
            panic!("a document that states no version reads no older one");
        };
        assert!(
            oldest <= version.newest,
            "the oldest version read is above the one written"
        );
        Self {
            version: Some(Version { oldest, ..version }),
            ..self
        }
    }

    /// Requires documents to start with `prefix` bytes before their JSON; files missing it fail
    /// with `Why::Unmarked`.
    #[must_use]
    pub const fn preceded_by(self, prefix: &'static [u8]) -> Self {
        Self { prefix, ..self }
    }

    #[must_use]
    pub const fn ending_with_newline(self) -> Self {
        Self {
            newline: true,
            ..self
        }
    }

    #[must_use]
    pub const fn compact(self) -> Self {
        Self {
            compact: true,
            ..self
        }
    }

    /// Readable by its owner alone, in a directory only its owner can enter:
    /// what the document says is as private as mail.
    #[must_use]
    pub const fn owner_only(self) -> Self {
        Self {
            owner_only: true,
            ..self
        }
    }

    /// On the disk before it takes the old one's place, so a machine that
    /// loses power just after a save comes back with either document whole.
    #[must_use]
    pub const fn synced(self) -> Self {
        Self {
            synced: true,
            ..self
        }
    }

    /// A cache rather than anybody's own work: a document that cannot be read
    /// is replaced by the next save rather than set aside.
    #[must_use]
    pub const fn expendable(self) -> Self {
        Self {
            expendable: true,
            ..self
        }
    }

    #[must_use]
    pub const fn newest(&self) -> Option<u32> {
        match self.version {
            Some(version) => Some(version.newest),
            None => None,
        }
    }

    #[must_use]
    pub const fn oldest(&self) -> Option<u32> {
        match self.version {
            Some(version) => Some(version.oldest),
            None => None,
        }
    }

    #[must_use]
    pub const fn version_key(&self) -> Option<&'static str> {
        match self.version {
            Some(version) => Some(version.key),
            None => None,
        }
    }

    /// Retained for older callers. Documents have no fixed byte limit.
    #[must_use]
    pub const fn max_bytes(&self) -> u64 {
        u64::MAX
    }
}

/// Persistable document type; `Saved` types must not declare a version field because the store
/// writes `FORMAT`'s version key and strips it before deserializing.
pub trait Saved: Serialize + DeserializeOwned {
    const FORMAT: Format;

    /// Migrates `older` (version key already stripped, `stated` in `oldest..newest`) into `Self`;
    /// defaults to direct deserialization when only defaulted fields were added. Errors feed
    /// `Unreadable`.
    fn carry_forward(stated: u32, older: Value) -> Result<Self, String> {
        let _ = stated;
        serde_json::from_value(older).map_err(|error| error.to_string())
    }

    /// Post-read normalization and validation hook called for every version (e.g., to repair or
    /// reject hand-edited inconsistencies). Errors feed `Unreadable`.
    fn settled(self) -> Result<Self, String> {
        Ok(self)
    }

    /// Version tag to write for this instance (defaults to `FORMAT.newest()`; must stay in
    /// `oldest..=newest`). Override to keep files readable by older app versions until newer
    /// features are used.
    fn version_to_write(&self) -> u32 {
        Self::FORMAT.newest().unwrap_or(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable {
    path: PathBuf,
    why: Why,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    Unopenable(String),
    /// It does not begin with the mark every document of its kind begins
    /// with ([`Format::preceded_by`]).
    Unmarked,
    NotRegular,
    NoMemory,
    /// A picture in it needs more memory than is free, said before the
    /// memory was allocated.
    NeedsMemory(crate::memory::Shortfall),
    TooLarge {
        limit: u64,
    },
    NotThisDocument(String),
    NoVersion,
    Older {
        stated: u32,
        oldest: u32,
    },
    Newer {
        stated: u32,
        newest: u32,
    },
}

impl Unreadable {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn why(&self) -> &Why {
        &self.why
    }

    /// Whether a newer version of the app wrote it, which is the one case a
    /// person can do something about by updating.
    #[must_use]
    pub fn is_newer(&self) -> bool {
        matches!(self.why, Why::Newer { .. })
    }
}

impl fmt::Display for Why {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unopenable(error) => write!(formatter, "could not be read ({error})"),
            Self::NotRegular => formatter.write_str("is not a regular file"),
            Self::NoMemory => formatter
                .write_str("could not be read because this machine does not have enough memory"),
            Self::NeedsMemory(shortfall) => {
                write!(formatter, "could not be read because {shortfall}")
            }
            Self::Unmarked => formatter.write_str("is not a document this app writes"),
            Self::TooLarge { .. } => formatter.write_str("is larger than anything this app writes"),
            Self::NotThisDocument(detail) => write!(formatter, "could not be read ({detail})"),
            Self::NoVersion => {
                formatter.write_str("does not say which version of this app wrote it")
            }
            Self::Older { stated, oldest } => write!(
                formatter,
                "was written by an older version of this app (version {stated}), and this one \
                 reads version {oldest} onwards"
            ),
            Self::Newer { stated, newest } => write!(
                formatter,
                "was written by a newer version of this app (version {stated}), and this one \
                 reads up to version {newest}"
            ),
        }
    }
}

impl fmt::Display for Unreadable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}.", self.path.display(), self.why)
    }
}

impl std::error::Error for Unreadable {}

impl From<Unreadable> for String {
    fn from(unreadable: Unreadable) -> Self {
        unreadable.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unwritable {
    path: PathBuf,
    detail: String,
}

impl Unwritable {
    fn new(path: &Path, detail: impl fmt::Display) -> Self {
        Self {
            path: path.to_owned(),
            detail: detail.to_string(),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for Unwritable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} could not be written ({}).",
            self.path.display(),
            self.detail
        )
    }
}

impl std::error::Error for Unwritable {}

impl From<Unwritable> for String {
    fn from(unwritable: Unwritable) -> Self {
        unwritable.to_string()
    }
}

pub struct Document<T> {
    path: PathBuf,
    kind: PhantomData<fn() -> T>,
}

impl<T> Clone for Document<T> {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            kind: PhantomData,
        }
    }
}

impl<T> fmt::Debug for Document<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Document")
            .field("path", &self.path)
            .finish()
    }
}

impl<T> PartialEq for Document<T> {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl<T> Eq for Document<T> {}

impl<T: Saved> Document<T> {
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            kind: PhantomData,
        }
    }

    #[must_use]
    pub fn in_directory(directory: impl AsRef<Path>, file: &str) -> Self {
        Self::at(directory.as_ref().join(file))
    }

    #[must_use]
    pub fn of_session(home: Home, directory: &str, file: &str) -> Option<Self> {
        home.app_directory(directory)
            .map(|directory| Self::in_directory(directory, file))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Option<T>, Unreadable> {
        read_regular(&self.path)
            .and_then(|bytes| bytes.map(|bytes| from_bytes(&bytes)).transpose())
            .map_err(|why| Unreadable {
                path: self.path.clone(),
                why,
            })
    }

    pub fn load_or_default(&self) -> Result<T, Unreadable>
    where
        T: Default,
    {
        self.load().map(Option::unwrap_or_default)
    }

    /// Atomically writes `document`, first setting aside any unreadable existing file as
    /// `<name>.unreadable[-N]` unless `FORMAT.expendable`. Errors if another writer holds the lock.
    pub fn save(&self, document: &T) -> Result<(), Unwritable> {
        self.try_save(document)?.ok_or_else(|| {
            Unwritable::new(&self.path, "another writer is saving this document; retry")
        })
    }

    /// Non-blocking `save`: returns `Ok(None)` before reading, encoding, or setting aside any file
    /// if the write lock is busy, so callers can retry on a later tick.
    pub fn try_save(&self, document: &T) -> Result<Option<()>, Unwritable> {
        let Some(_lock) = self.try_write_lock()? else {
            return Ok(None);
        };
        let bytes = to_bytes(document).map_err(|detail| Unwritable::new(&self.path, detail))?;
        if !T::FORMAT.expendable && self.load().is_err() {
            self.set_aside()?;
        }
        self.write(&bytes)?;
        Ok(Some(()))
    }

    /// Replaces the document and deletes `.unreadable*` backups under one exclusive lock so no
    /// writer can race a new backup in between; safe to retry if backup removal fails.
    pub fn replace_and_forget_backups_waiting(&self, document: &T) -> Result<(), Unwritable> {
        let _lock = crate::lock::HeldLock::exclusive_for(
            self.open_write_lock()?,
            crate::lock::LockPurpose::named("saved_document_write"),
        )
        .map_err(|error| Unwritable::new(&self.path, error))?;
        let bytes = to_bytes(document).map_err(|detail| Unwritable::new(&self.path, detail))?;
        self.write(&bytes)?;
        let name = self
            .path
            .file_name()
            .ok_or_else(|| Unwritable::new(&self.path, "it names no file"))?;
        let prefix = set_aside_name(name, 1);
        let directory = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        for entry in fs::read_dir(directory).map_err(|error| Unwritable::new(&self.path, error))? {
            let entry = entry.map_err(|error| Unwritable::new(&self.path, error))?;
            let candidate = entry.file_name();
            // OsStr's byte view preserves Unix names without lossy conversion.
            let suffix = candidate
                .as_encoded_bytes()
                .strip_prefix(prefix.as_encoded_bytes());
            let is_backup = suffix.is_some_and(|suffix| {
                suffix.is_empty()
                    || suffix.strip_prefix(b"-").is_some_and(|digits| {
                        !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
                    })
            });
            if is_backup {
                match fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(Unwritable::new(&self.path, error)),
                }
            }
        }
        if T::FORMAT.synced {
            File::open(directory)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| Unwritable::new(&self.path, error))?;
        }
        Ok(())
    }

    /// Atomic read-modify-write against current on-disk state (safe across concurrent windows);
    /// leaves unreadable files untouched and writes nothing if `change` returns `Err`.
    pub fn update<R, E>(&self, change: impl FnOnce(&mut T) -> Result<R, E>) -> Result<(T, R), E>
    where
        T: Default,
        E: From<Unreadable> + From<Unwritable>,
    {
        self.try_update(change)?.ok_or_else(|| {
            Unwritable::new(&self.path, "another writer is saving this document; retry").into()
        })
    }

    /// Non-blocking `update` (`Ok(None)` without calling `change` if busy); locks a separate
    /// lockfile so atomic rename replacement never changes the lock inode writers synchronize on.
    pub fn try_update<R, E>(
        &self,
        change: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<Option<(T, R)>, E>
    where
        T: Default,
        E: From<Unreadable> + From<Unwritable>,
    {
        let Some(_lock) = self.try_write_lock()? else {
            return Ok(None);
        };
        let mut document = self.load_or_default()?;
        let outcome = change(&mut document)?;
        let bytes = to_bytes(&document).map_err(|detail| Unwritable::new(&self.path, detail))?;
        self.write(&bytes)?;
        Ok(Some((document, outcome)))
    }

    pub fn try_write_lock(&self) -> Result<Option<crate::lock::HeldLock>, Unwritable> {
        crate::lock::HeldLock::try_exclusive_for(
            self.open_write_lock()?,
            crate::lock::LockPurpose::named("saved_document_write"),
        )
        .map(|lock| lock.ok())
        .map_err(|error| Unwritable::new(&self.path, error))
    }

    /// Wait for the shared lock, read the latest document, change and write it.
    /// Only for background writers: window writers use `try_update`.
    pub fn update_waiting<R, E>(
        &self,
        change: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<(T, R), E>
    where
        T: Default,
        E: From<Unreadable> + From<Unwritable>,
    {
        let _lock = crate::lock::HeldLock::exclusive_for(
            self.open_write_lock()?,
            crate::lock::LockPurpose::named("saved_document_write"),
        )
        .map_err(|error| Unwritable::new(&self.path, error))?;
        let mut document = self.load_or_default()?;
        let outcome = change(&mut document)?;
        let bytes = to_bytes(&document).map_err(|detail| Unwritable::new(&self.path, detail))?;
        self.write(&bytes)?;
        Ok((document, outcome))
    }

    /// Background-worker-only blocking update that recovers permanently unreadable documents, while
    /// still refusing transient I/O or memory errors without modifying the file.
    pub fn update_recovering_waiting<R, E>(
        &self,
        change: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<(T, R), E>
    where
        T: Default,
        E: From<Unreadable> + From<Unwritable>,
    {
        self.update_recovering_waiting_with_status(change)
            .map(|(document, outcome, _)| (document, outcome))
    }

    /// Like `update_recovering_waiting`, returning the permanent `Unreadable` refusal actually
    /// observed and recovered under lock (`None` if readable/absent then; an earlier unlocked
    /// refusal does not imply recovery here).
    pub fn update_recovering_waiting_with_status<R, E>(
        &self,
        change: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<(T, R, Option<Unreadable>), E>
    where
        T: Default,
        E: From<Unreadable> + From<Unwritable>,
    {
        self.update_recovering_with_read(|| self.load_or_default(), change)
    }

    fn update_recovering_with_read<R, E>(
        &self,
        read: impl FnOnce() -> Result<T, Unreadable>,
        change: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<(T, R, Option<Unreadable>), E>
    where
        T: Default,
        E: From<Unreadable> + From<Unwritable>,
    {
        let _lock = crate::lock::HeldLock::exclusive_for(
            self.open_write_lock()?,
            crate::lock::LockPurpose::named("saved_document_write"),
        )
        .map_err(|error| Unwritable::new(&self.path, error))?;
        let (mut document, unreadable) = match read() {
            Ok(document) => (document, None),
            Err(error) if matches!(error.why(), Why::Unopenable(_) | Why::NoMemory) => {
                return Err(error.into());
            }
            Err(error) => (T::default(), Some(error)),
        };
        let outcome = change(&mut document)?;
        let bytes = to_bytes(&document).map_err(|detail| Unwritable::new(&self.path, detail))?;
        if unreadable.is_some() && !T::FORMAT.expendable {
            self.set_aside()?;
        }
        self.write(&bytes)?;
        Ok((document, outcome, unreadable))
    }

    /// Do not unlink this lock sidecar while processes may open or hold it: lock takers do not
    /// revalidate the inode.
    pub fn write_lock_path(&self) -> Result<PathBuf, Unwritable> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut name = self
            .path
            .file_name()
            .ok_or_else(|| Unwritable::new(&self.path, "it names no file"))?
            .to_os_string();
        name.push(".write-lock");
        Ok(parent.join(name))
    }

    fn open_write_lock(&self) -> Result<File, Unwritable> {
        let path = self.write_lock_path()?;
        make_directory(path.parent().unwrap_or(Path::new(".")), T::FORMAT)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(
                i32::try_from(rustix::fs::OFlags::NONBLOCK.bits())
                    .expect("O_NONBLOCK fits in an int"),
            )
            .open(&path)
            .map_err(|error| Unwritable::new(&self.path, error))?;
        if !file
            .metadata()
            .map_err(|error| Unwritable::new(&self.path, error))?
            .is_file()
        {
            return Err(Unwritable::new(
                &self.path,
                "the write lock is not a regular file",
            ));
        }
        Ok(file)
    }

    fn write(&self, bytes: &[u8]) -> Result<(), Unwritable> {
        write_whole(&self.path, bytes, T::FORMAT)
    }

    fn set_aside(&self) -> Result<(), Unwritable> {
        let Some(name) = self.path.file_name() else {
            return Err(Unwritable::new(&self.path, "it names no file"));
        };
        for attempt in 1..=u64::MAX {
            let aside = self.path.with_file_name(set_aside_name(name, attempt));
            match move_without_replacing(&self.path, &aside) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                // Somebody else set it aside, or removed it, first.
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => {
                    return Err(Unwritable::new(
                        &self.path,
                        format_args!(
                            "the copy this app could not read could not be set aside: {error}"
                        ),
                    ))
                }
            }
        }
        Err(Unwritable::new(
            &self.path,
            format_args!("no unused name can be represented for a copy of this document"),
        ))
    }
}

/// Atomically writes raw `bytes` to `path` after ensuring its parent directory exists; public for
/// non-JSON files needing the same care (only `Format::owner_only` and `Format::synced` apply).
pub fn write_whole(path: &Path, bytes: &[u8], format: Format) -> Result<(), Unwritable> {
    let unwritable = |error: io::Error| Unwritable::new(path, error);
    let synced_replacement = if format.synced {
        Some(
            seeddesk_atomic_file::Replacing::create_with_parent_directories(
                path,
                format.owner_only.then(|| fs::Permissions::from_mode(0o700)),
                true,
            )
            .map_err(unwritable)?,
        )
    } else {
        None
    };
    if let Some(directory) = path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
    {
        make_directory(directory, format)?;
    }
    if !format.owner_only && !format.synced {
        return seeddesk_atomic_file::write(path, bytes).map_err(unwritable);
    }
    let mut replacing = match synced_replacement {
        Some(replacing) => replacing,
        None => seeddesk_atomic_file::Replacing::create(path).map_err(unwritable)?,
    };
    if format.owner_only {
        replacing
            .file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(unwritable)?;
    }
    replacing.write_all(bytes).map_err(unwritable)?;
    if format.synced {
        return if format.owner_only {
            replacing
                .commit_synced_with_permissions(fs::Permissions::from_mode(0o600))
                .map_err(unwritable)
        } else {
            replacing.commit_synced().map_err(unwritable)
        };
    }
    if format.owner_only {
        replacing
            .commit_with_permissions(fs::Permissions::from_mode(0o600))
            .map_err(unwritable)
    } else {
        replacing.commit().map_err(unwritable)
    }
}

/// Creates `directory` and missing parents; enforces `0o700` on `directory` even if pre-existing
/// when `owner_only`, and fsyncs new directory entries when `synced` (including write-lock setup).
pub fn make_directory(directory: &Path, format: Format) -> Result<(), Unwritable> {
    let made = seeddesk_atomic_file::create_directories(
        directory,
        format.owner_only.then(|| fs::Permissions::from_mode(0o700)),
        format.synced,
    )
    .and_then(|()| {
        if format.owner_only && fs::metadata(directory)?.permissions().mode() & 0o777 != 0o700 {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
        } else {
            Ok(())
        }
    });
    made.map_err(|error| Unwritable::new(directory, error))
}

fn set_aside_name(name: &std::ffi::OsStr, attempt: u64) -> OsString {
    let mut aside = name.to_os_string();
    aside.push(".unreadable");
    if attempt > 1 {
        aside.push(format!("-{attempt}"));
    }
    aside
}

/// Rename `from` to `to` unless something is already called `to`. Where the
/// filesystem cannot rename that way, a second link and the removal of the
/// first do the same without ever replacing anything.
fn move_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    match seeddesk_filesystem::rename_exclusive(from, to) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS) => {
            fs::hard_link(from, to)?;
            fs::remove_file(from)
        }
        Err(error) => Err(error.into()),
    }
}

/// Open without waiting for a pipe's writer, then check the descriptor itself.
/// This avoids a path-check/open race and refuses endless devices before reads.
pub fn open_regular(path: &Path) -> Result<Option<File>, Why> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(
            i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).expect("O_NONBLOCK fits in an int"),
        )
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Why::Unopenable(error.to_string())),
    };
    if !file
        .metadata()
        .map_err(|error| Why::Unopenable(error.to_string()))?
        .is_file()
    {
        return Err(Why::NotRegular);
    }
    Ok(Some(file))
}

/// Read a regular file incrementally, with no format-specific byte cap.
/// Call from a worker when the result is intended for a window.
pub fn read_regular(path: &Path) -> Result<Option<Vec<u8>>, Why> {
    open_regular(path)?.map(read_regular_file).transpose()
}

/// Read an opened regular descriptor, checking it even when the caller opened it.
pub fn read_regular_file(file: File) -> Result<Vec<u8>, Why> {
    read_regular_file_checked(file, false, None, |_| {}).map(|(bytes, _)| bytes)
}

/// Read one stable version through an already-opened descriptor. The returned
/// metadata belongs to that descriptor, never a later lookup of its pathname.
pub fn read_regular_file_versioned(file: File) -> Result<(Vec<u8>, fs::Metadata), Why> {
    read_regular_file_checked(file, true, None, |_| {})
}

/// Versioned read gated on free memory holding `copies * file_len`; reserves `file_len + 1` once
/// and aborts as changed if the file grows past `file_len` so memory never exceeds admission.
pub fn read_regular_file_versioned_admitted(
    file: File,
    copies: u64,
) -> Result<(Vec<u8>, fs::Metadata), Why> {
    read_regular_file_checked(file, true, Some(copies), |_| {})
}

const CHANGED_WHILE_READ: &str = "The file changed while it was being read. Try opening it again.";

fn read_regular_file_checked(
    mut file: File,
    stable: bool,
    admitted: Option<u64>,
    mut after_chunk: impl FnMut(&Vec<u8>),
) -> Result<(Vec<u8>, fs::Metadata), Why> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file
        .metadata()
        .map_err(|error| Why::Unopenable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(Why::NotRegular);
    }
    let mut bytes = Vec::new();
    // The most the admitted buffer holds: one byte past the length, which is
    // enough to see that the file grew.
    let room = match admitted {
        Some(copies) => {
            let length = metadata.len();
            let needed = length.saturating_mul(copies);
            crate::memory::require_stated(needed);
            crate::memory::admit(None, needed).map_err(Why::NeedsMemory)?;
            let room = usize::try_from(length.saturating_add(1)).map_err(|_| Why::NoMemory)?;
            crate::memory::require_stated(length.saturating_add(1));
            crate::memory::reserve(&mut bytes, room, None).map_err(Why::NeedsMemory)?;
            Some(room)
        }
        None => None,
    };
    let version = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    let mut chunk = [0; 64 * 1024];
    loop {
        let wanted = room.map_or(chunk.len(), |room| (room - bytes.len()).min(chunk.len()));
        let count = match file.read(&mut chunk[..wanted]) {
            Ok(0) => {
                let after = file
                    .metadata()
                    .map_err(|error| Why::Unopenable(error.to_string()))?;
                if stable
                    && (version(&metadata) != version(&after) || after.len() != bytes.len() as u64)
                {
                    return Err(Why::Unopenable(CHANGED_WHILE_READ.into()));
                }
                return Ok((bytes, after));
            }
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(Why::Unopenable(error.to_string())),
        };
        bytes.try_reserve(count).map_err(|_| Why::NoMemory)?;
        bytes.extend_from_slice(&chunk[..count]);
        after_chunk(&bytes);
        // Past its starting length the file changed, which the end-of-file
        // check would say as well; saying it now keeps the buffer at its room.
        if room.is_some_and(|room| bytes.len() == room) {
            return Err(Why::Unopenable(CHANGED_WHILE_READ.into()));
        }
    }
}

/// A read's cooperative cancellation view. A task's explicit cancellation and
/// its storage owner's supersession reach the same checks, without a watcher.
/// An already executing system call or decoder must return before observing it.
#[derive(Clone, Default)]
pub struct Cancellation {
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    admission: Option<(crate::storage_admission::Owner, u64)>,
}

impl Cancellation {
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
            || self
                .admission
                .as_ref()
                .is_some_and(|(owner, generation)| !owner.is_current(*generation))
    }

    fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Per-window read intent sharing storage admission (at most 2 unfinished ops per location); a new
/// submit replaces only this owner's pending intent, and cancelling/superseding does not free an
/// active slot until its syscall or decoder returns.
pub struct Reads {
    owner: crate::storage_admission::Owner,
}

impl Reads {
    #[must_use]
    pub fn new() -> Self {
        Self {
            owner: crate::storage_admission::Owner::new(),
        }
    }

    /// Replaces this owner's read (non-blocking poll; worker start/unwind failures surface as named
    /// task errors). Opens the exact cell-resolved `path`; keep the user's original path separately
    /// for identity.
    pub fn submit<T: Send + 'static>(
        &mut self,
        path: PathBuf,
        operation: &'static str,
        read: impl FnOnce(&Cancellation, &Path) -> Result<T, String> + Send + 'static,
    ) -> ReadTask<T> {
        let (cancellation, work) = self.prepare(read);
        let result = crate::storage_admission::read(&self.owner, path, move |_, path| work(path));
        ReadTask {
            result,
            cancellation,
            operation: Some(operation),
        }
    }

    fn prepare<T: Send + 'static>(
        &mut self,
        read: impl FnOnce(&Cancellation, &Path) -> Result<T, String> + Send + 'static,
    ) -> (
        Cancellation,
        impl FnOnce(&Path) -> Result<T, String> + Send + 'static,
    ) {
        let generation = self.owner.supersede();
        let cancellation = Cancellation {
            cancelled: Default::default(),
            admission: Some((self.owner.clone(), generation)),
        };
        let stop = cancellation.clone();
        let work = move |path: &Path| {
            if stop.is_cancelled() {
                return Err("Reading was cancelled.".into());
            }
            let result = read(&stop, path);
            if stop.is_cancelled() {
                // Release obsolete success/error payloads on the worker.
                Err("Reading was cancelled.".into())
            } else {
                result
            }
        };
        (cancellation, work)
    }

    /// Abandon this owner's current read and remove its pending intent, without
    /// waiting for active work. The next deliberate request gets a fresh token.
    pub fn cancel(&mut self) {
        self.owner.supersede();
    }

    #[must_use]
    pub fn waiting(&self) -> bool {
        self.owner.waiting(self.owner.generation())
    }
}

impl Default for Reads {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Reads {
    fn drop(&mut self) {
        self.owner.close();
    }
}

/// One read and format validation running off the window's thread.
/// Polling never waits. Dropping the task signals cancellation and discards its
/// eventual answer. Tasks submitted by [`Reads`] also fence owner supersession.
pub struct ReadTask<T> {
    result: std::sync::mpsc::Receiver<Result<T, String>>,
    cancellation: Cancellation,
    operation: Option<&'static str>,
}

impl<T: Send + 'static> ReadTask<T> {
    #[must_use]
    pub fn from_receiver(result: std::sync::mpsc::Receiver<Result<T, String>>) -> Self {
        Self {
            result,
            cancellation: Cancellation::default(),
            operation: None,
        }
    }

    pub fn ready(result: Result<T, String>) -> Self {
        let (send, receive) = std::sync::mpsc::channel();
        let _ = send.send(result);
        Self::from_receiver(receive)
    }

    pub fn start(
        read: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_cancellable(move |_| read())
    }

    pub fn start_cancellable(
        read: impl FnOnce(&std::sync::atomic::AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_for(None, read)
    }

    pub fn start_cancellable_named(
        operation: &'static str,
        work: impl FnOnce(&std::sync::atomic::AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_for(Some(operation), work)
    }

    fn start_for(
        operation: Option<&'static str>,
        read: impl FnOnce(&std::sync::atomic::AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (send, receive) = std::sync::mpsc::channel();
        let cancellation = Cancellation::default();
        let stop = cancellation.cancelled.clone();
        std::thread::Builder::new()
            .name("document-read".into())
            .spawn(move || {
                let _ = send.send(read(&stop));
            })
            .map_err(|error| {
                format!(
                    "This machine could not start {}: {error}",
                    operation.unwrap_or("reading the document")
                )
            })?;
        Ok(Self {
            result: receive,
            cancellation,
            operation,
        })
    }

    /// Signals cancellation without joining or waiting: admitted tasks stop publishing (call
    /// `Reads::cancel` too to drop queued intent), while legacy standalone tasks retain their
    /// completion result.
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    fn superseded(&self) -> bool {
        self.cancellation.admission.is_some() && self.cancellation.is_cancelled()
    }

    fn stopped(&self) -> String {
        self.operation.map_or_else(
            || "The document reader stopped before finishing. This machine may not have enough memory.".into(),
            |operation| format!("The worker stopped before finishing {operation}. This machine may not have enough memory."),
        )
    }

    /// Take a completed result without waiting; report a stopped worker.
    /// Superseded admitted tasks publish neither answers nor stopped errors.
    pub fn poll(&self) -> Option<Result<T, String>> {
        let result = match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(self.stopped())),
        };
        if self.superseded() {
            None
        } else {
            result
        }
    }

    /// Blocks until worker completion (for tests and non-window callers only); errors if reading
    /// failed or the worker stopped without an answer.
    pub fn finish(self) -> Result<T, String> {
        let result = self.result.recv().map_err(|_| {
            self.operation.map_or_else(
                || "The document reader stopped before finishing.".to_owned(),
                |_| self.stopped(),
            )
        })?;
        if self.superseded() {
            Err("Reading was cancelled.".into())
        } else {
            result
        }
    }
}

impl<T> Drop for ReadTask<T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

/// Non-cancellable off-thread operation (dropping discards the result while work finishes; worker
/// is never joined). Callers must serialize per destination, fence results, and drop the handle
/// once `poll()` returns `Some` (a second poll reports disconnected).
pub struct OperationTask<T, E = String> {
    result: std::sync::mpsc::Receiver<Result<T, E>>,
}

impl<T: Send + 'static> OperationTask<T> {
    pub const fn from_receiver(result: std::sync::mpsc::Receiver<Result<T, String>>) -> Self {
        Self::from_receiver_typed(result)
    }
    pub fn ready(result: Result<T, String>) -> Self {
        Self::ready_typed(result)
    }
    pub fn start(
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_typed(work, wake)
    }
}

impl<T: Send + 'static, E: From<String> + Send + 'static> OperationTask<T, E> {
    #[must_use]
    pub const fn from_receiver_typed(result: std::sync::mpsc::Receiver<Result<T, E>>) -> Self {
        Self { result }
    }

    #[must_use]
    pub fn ready_typed(result: Result<T, E>) -> Self {
        let (send, receive) = std::sync::mpsc::channel();
        let _ = send.send(result);
        Self::from_receiver_typed(receive)
    }

    /// Runs `work` off-thread and invokes `wake` once an answer is ready or even if the worker
    /// unwinds; if starting the worker fails, `work` has not run.
    pub fn start_typed(
        work: impl FnOnce() -> Result<T, E> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<Self, E> {
        struct Wake<F: FnOnce()>(Option<F>);
        impl<F: FnOnce()> Drop for Wake<F> {
            fn drop(&mut self) {
                if let Some(wake) = self.0.take() {
                    wake();
                }
            }
        }
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("document-operation".into())
            .spawn(move || {
                let _wake = Wake(Some(wake));
                // Drop the sender before waking, including during unwinding.
                let send = send;
                let _ = send.send(work());
            })
            .map_err(|error| {
                E::from(format!(
                    "This machine could not start the work in the background: {error}."
                ))
            })?;
        Ok(Self::from_receiver_typed(receive))
    }

    /// Test-only wait consuming the single result without joining the worker (absent in app
    /// builds).
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_for_test(self) -> Result<T, E> {
        self.finish_on_shutdown()
    }

    /// Blocks for the result on shutdown after the window loop ends (never call while input can
    /// arrive); consumes the channel without joining the worker.
    pub fn finish_on_shutdown(self) -> Result<T, E> {
        self.result.recv().map_err(|_| {
            E::from("The work in the background stopped before finishing.".to_owned())
        })?
    }

    pub fn poll(&self) -> Option<Result<T, E>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(E::from(
                "The work in the background stopped before finishing.".to_owned(),
            ))),
        }
    }
}

pub fn read_bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, Why> {
    open_regular(path)?
        .map(|file| read_bounded_file(file, limit))
        .transpose()
}

/// Read an already opened file, refusing its length before reading any bytes.
/// The read itself also stops at `limit + 1`, in case the file grows.
pub fn read_bounded_file(file: File, limit: u64) -> Result<Vec<u8>, Why> {
    let size = file
        .metadata()
        .map_err(|error| Why::Unopenable(error.to_string()))?
        .len();
    read_bounded_from(file, size, limit)
}

fn read_bounded_from(reader: impl Read, size: u64, limit: u64) -> Result<Vec<u8>, Why> {
    if size > limit {
        return Err(Why::TooLarge { limit });
    }
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| Why::Unopenable(error.to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(Why::TooLarge { limit });
    }
    Ok(bytes)
}

/// Parses raw bytes (e.g., pasted or IPC) through prefix/version validation, `carry_forward`, and
/// `settled`.
pub fn from_bytes<T: Saved>(bytes: &[u8]) -> Result<T, Why> {
    let not_this = |error: serde_json::Error| Why::NotThisDocument(error.to_string());
    let Some(bytes) = bytes.strip_prefix(T::FORMAT.prefix) else {
        return Err(Why::Unmarked);
    };
    let Some(version) = T::FORMAT.version else {
        let document: T = serde_json::from_slice(bytes).map_err(not_this)?;
        return document.settled().map_err(Why::NotThisDocument);
    };
    let mut value: Value = serde_json::from_slice(bytes).map_err(not_this)?;
    let Value::Object(fields) = &mut value else {
        return Err(Why::NotThisDocument(
            "it is not a document of this kind".to_owned(),
        ));
    };
    let stated = match fields.remove(version.key) {
        None => return Err(Why::NoVersion),
        Some(stated) => stated
            .as_u64()
            .map(|stated| u32::try_from(stated).unwrap_or(u32::MAX))
            .ok_or_else(|| Why::NotThisDocument("its version is not a whole number".to_owned()))?,
    };
    if stated > version.newest {
        return Err(Why::Newer {
            stated,
            newest: version.newest,
        });
    }
    if stated < version.oldest {
        return Err(Why::Older {
            stated,
            oldest: version.oldest,
        });
    }
    let document = if stated == version.newest {
        serde_json::from_value(value).map_err(not_this)?
    } else {
        T::carry_forward(stated, value).map_err(Why::NotThisDocument)?
    };
    document.settled().map_err(Why::NotThisDocument)
}

/// Serializes `document` with its version stamped as the first JSON field; errors if a versioned
/// type does not serialize as a JSON object or `version_to_write()` is outside `oldest..=newest`.
pub fn to_bytes<T: Saved>(document: &T) -> Result<Vec<u8>, String> {
    let format = T::FORMAT;
    let encoded = if format.compact {
        serde_json::to_vec(document)
    } else {
        serde_json::to_vec_pretty(document)
    };
    let body = encoded.map_err(|error| format!("this could not be written down: {error}"))?;
    let mut bytes = format.prefix.to_vec();
    match format.version {
        None => bytes.extend_from_slice(&body),
        Some(version) => stamped(
            &mut bytes,
            &body,
            version,
            document.version_to_write(),
            format,
        )?,
    }
    if format.newline {
        bytes.push(b'\n');
    }
    Ok(bytes)
}

fn stamped(
    bytes: &mut Vec<u8>,
    body: &[u8],
    version: Version,
    stated: u32,
    format: Format,
) -> Result<(), String> {
    if !(version.oldest..=version.newest).contains(&stated) {
        return Err(format!(
            "version {stated} is not one this app writes (it writes {} to {})",
            version.oldest, version.newest
        ));
    }
    let Some(rest) = body.strip_prefix(b"{") else {
        return Err("a document that states its version has to be a JSON object".to_owned());
    };
    debug_assert!(
        serde_json::from_slice::<serde_json::Map<String, Value>>(body)
            .is_ok_and(|fields| !fields.contains_key(version.key)),
        "the type saved carries the version key {:?} itself; the store writes it",
        version.key
    );
    let key = serde_json::to_string(version.key).map_err(|error| error.to_string())?;
    let empty = rest == b"}";
    bytes.reserve(body.len() + key.len() + 16);
    bytes.push(b'{');
    if format.compact {
        bytes.extend_from_slice(key.as_bytes());
        bytes.push(b':');
        bytes.extend_from_slice(stated.to_string().as_bytes());
        if !empty {
            bytes.push(b',');
        }
    } else {
        bytes.extend_from_slice(b"\n  ");
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(b": ");
        bytes.extend_from_slice(stated.to_string().as_bytes());
        bytes.extend_from_slice(if empty { b"\n" } else { b"," });
    }
    bytes.extend_from_slice(rest);
    Ok(())
}

#[path = "saved_unix_path.rs"]
pub mod unix_path;

#[cfg(test)]
mod tests {
    use super::{from_bytes, to_bytes, Document, Format, Saved, Unreadable, Unwritable, Why};
    use crate::test_support::Directory;
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_versioned_read_rejects_a_file_rewritten_between_chunks() {
        use std::io::{Seek, SeekFrom, Write};
        let directory = Directory::new("versioned-read-change");
        let path = directory.join("note");
        directory.write("note", vec![b'a'; 128 * 1024]);
        let file = std::fs::File::open(&path).unwrap();
        let mut changed = false;
        let result = super::read_regular_file_checked(file, true, None, |_| {
            if !changed {
                changed = true;
                let mut writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                writer.seek(SeekFrom::Start(64 * 1024)).unwrap();
                writer.write_all(&vec![b'b'; 64 * 1024]).unwrap();
                writer.write_all(b"longer").unwrap();
            }
        });
        assert!(matches!(result, Err(Why::Unopenable(reason)) if reason.contains("changed while")));
        let (bytes, metadata) =
            super::read_regular_file_versioned(std::fs::File::open(path).unwrap()).unwrap();
        assert_eq!(metadata.len(), bytes.len() as u64);
        assert!(bytes.ends_with(b"longer"));
    }

    #[test]
    fn an_admitted_read_refuses_a_file_past_the_free_memory_before_reading_it() {
        let directory = Directory::new("admitted-read-refused");
        let path = directory.join("sparse");
        // A sparse file: it takes no disk but is 64 MiB long.
        directory.write("sparse", b"");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        crate::memory::with_free(Some(16 << 20), || {
            let file = std::fs::File::open(&path).unwrap();
            let refused = super::read_regular_file_versioned_admitted(file, 2);
            assert!(
                matches!(&refused, Err(Why::NeedsMemory(shortfall))
                    if shortfall.needed == 128 << 20 && shortfall.free == Some(16 << 20)),
                "{refused:?}"
            );
            assert_eq!(crate::memory::largest_attempt(), 0, "nothing was allocated");
        });
    }

    #[test]
    fn an_admitted_read_stops_at_its_room_when_the_file_grows() {
        use std::io::Write;
        let directory = Directory::new("admitted-read-grows");
        let path = directory.join("note");
        let length = 128 * 1024;
        directory.write("note", vec![b'a'; length]);
        let file = std::fs::File::open(&path).unwrap();
        let mut grown = false;
        let mut capacity = 0;
        let result = super::read_regular_file_checked(file, true, Some(2), |bytes| {
            capacity = bytes.capacity();
            if !grown {
                grown = true;
                let mut writer = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                writer.write_all(&vec![b'b'; 256 * 1024]).unwrap();
            }
        });
        assert!(matches!(result, Err(Why::Unopenable(reason)) if reason.contains("changed while")));
        assert_eq!(capacity, length + 1, "the buffer never grew past its room");
    }

    #[test]
    fn an_admitted_read_reads_a_file_that_fits() {
        let directory = Directory::new("admitted-read-fits");
        directory.write("note", b"hello");
        let file = std::fs::File::open(directory.join("note")).unwrap();
        let (bytes, metadata) = super::read_regular_file_versioned_admitted(file, 2).unwrap();
        assert_eq!(bytes, b"hello");
        assert_eq!(metadata.len(), 5);
    }

    #[test]
    fn shutdown_operations_consume_success_failure_and_disconnection() {
        let (send, receive) = std::sync::mpsc::channel();
        let task = super::OperationTask::from_receiver(receive);
        send.send(Ok(42)).unwrap();
        assert_eq!(task.finish_on_shutdown(), Ok(42));
        assert_eq!(
            super::OperationTask::<()>::ready(Err("refused".into())).finish_on_shutdown(),
            Err("refused".into())
        );
        let (send, receive) = std::sync::mpsc::channel::<Result<(), String>>();
        drop(send);
        assert_eq!(
            super::OperationTask::from_receiver(receive).finish_on_shutdown(),
            Err("The work in the background stopped before finishing.".into())
        );
    }

    #[test]
    fn finishing_a_test_operation_preserves_success_failure_and_disconnection() {
        assert_eq!(
            super::OperationTask::ready(Ok(42)).finish_for_test(),
            Ok(42)
        );
        assert_eq!(
            super::OperationTask::<()>::ready(Err("refused".into())).finish_for_test(),
            Err("refused".into())
        );
        let (send, receive) = std::sync::mpsc::channel::<Result<(), String>>();
        drop(send);
        assert!(super::OperationTask::from_receiver(receive)
            .finish_for_test()
            .is_err());
    }

    #[test]
    fn document_operations_can_be_delivered_without_waiting_or_scheduling() {
        let (send, receive) = std::sync::mpsc::channel();
        let task = super::OperationTask::from_receiver(receive);
        assert_eq!(task.poll(), None);
        send.send(Ok(42)).unwrap();
        assert_eq!(task.poll(), Some(Ok(42)));
        assert_eq!(task.poll(), None);
        drop(send);
        assert!(task.poll().unwrap().is_err());
        assert_eq!(
            super::OperationTask::ready(Err::<(), _>("failed".into())).poll(),
            Some(Err("failed".into()))
        );
    }

    #[test]
    fn document_operation_wakes_only_after_its_answer_is_available() {
        let (wake, woke) = std::sync::mpsc::channel();
        let task = super::OperationTask::start(|| Ok(42), move || wake.send(()).unwrap()).unwrap();
        woke.recv().unwrap();
        assert_eq!(task.poll(), Some(Ok(42)));
    }

    #[test]
    fn dropping_a_document_operation_neither_cancels_nor_joins_it() {
        let (started, running) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let (finished, done) = std::sync::mpsc::channel();
        let task = super::OperationTask::start(
            move || {
                started.send(()).unwrap();
                gate.recv().unwrap();
                Ok(())
            },
            move || finished.send(()).unwrap(),
        )
        .unwrap();
        running.recv().unwrap();
        drop(task);
        // A joining drop would deadlock before this release.
        release.send(()).unwrap();
        done.recv().unwrap();
    }

    #[test]
    fn recovering_intents_never_set_aside_a_temporary_read_failure() {
        let directory = Directory::new("recovering-temporary-failures");
        let document = Document::<List>::at(directory.join("sites"));
        let original = to_bytes(&List::default()).unwrap();
        seeddesk_atomic_file::write(document.path(), &original).unwrap();
        for why in [
            Why::Unopenable("injected I/O refusal".into()),
            Why::NoMemory,
        ] {
            let refusal = Unreadable {
                path: document.path().to_owned(),
                why,
            };
            let expected = refusal.to_string();
            let result = document.update_recovering_with_read::<_, String>(
                || {
                    assert!(
                        document.try_write_lock().unwrap().is_none(),
                        "read runs under the writer lock"
                    );
                    Err(refusal)
                },
                |_| -> Result<(), String> {
                    panic!("a temporary read failure must not apply the edit")
                },
            );
            assert_eq!(result.unwrap_err(), expected);
            assert_eq!(std::fs::read(document.path()).unwrap(), original);
            assert!(!directory.join("sites.unreadable").exists());
        }
    }

    #[test]
    fn recovery_receipt_describes_only_this_locked_successful_transaction() {
        let directory = Directory::new("recovering-receipts");
        let first = Document::<List>::at(directory.join("sites"));
        let second = Document::<List>::at(first.path());
        let original = b"unreadable original";
        seeddesk_atomic_file::write(first.path(), original).unwrap();
        assert!(first.update_waiting::<_, String>(|_| Ok(())).is_err());

        // Another window repairs after the first window saw its strict refusal.
        let (repaired, outcome, receipt) = second
            .update_recovering_waiting_with_status::<_, String>(|list| {
                list.entries.push("other window".into());
                Ok(42)
            })
            .unwrap();
        assert_eq!(outcome, 42);
        assert_eq!(repaired.entries, ["other window"]);
        let receipt = receipt.expect("this transaction actually recovered");
        assert_eq!(receipt.path(), first.path());
        assert!(matches!(receipt.why(), Why::NotThisDocument(_)));
        assert_eq!(
            std::fs::read(directory.join("sites.unreadable")).unwrap(),
            original
        );

        let (latest, (), receipt) = first
            .update_recovering_waiting_with_status::<_, String>(|list| {
                list.entries.push("first window".into());
                Ok(())
            })
            .unwrap();
        assert!(
            receipt.is_none(),
            "the earlier refusal must not announce a second reset"
        );
        assert_eq!(latest.entries, ["other window", "first window"]);
        assert_eq!(first.load_or_default().unwrap(), latest);
        assert_eq!(
            std::fs::read(directory.join("sites.unreadable")).unwrap(),
            original
        );
    }

    #[test]
    fn absent_documents_and_refused_changes_do_not_report_recovery() {
        let directory = Directory::new("recovering-receipt-refusals");
        let document = Document::<List>::at(directory.join("sites"));
        let (_, (), receipt) = document
            .update_recovering_waiting_with_status::<_, String>(|_| Ok(()))
            .unwrap();
        assert!(receipt.is_none());
        let original = b"unreadable original";
        seeddesk_atomic_file::write(document.path(), original).unwrap();
        let result = document
            .update_recovering_waiting_with_status::<(), String>(|_| Err("change refused".into()));
        assert_eq!(result.unwrap_err(), "change refused");
        assert_eq!(std::fs::read(document.path()).unwrap(), original);
        assert!(!directory.join("sites.unreadable").exists());
    }

    /// A list, as an app keeps one: written as version 3, still reading 2,
    /// whose second version called the entries `items`.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct List {
        #[serde(default)]
        title: String,
        #[serde(default)]
        entries: Vec<String>,
    }

    impl Saved for List {
        const FORMAT: Format = Format::versioned("schema", 3, 256).reading_from(2);

        fn carry_forward(stated: u32, mut older: Value) -> Result<Self, String> {
            assert_eq!(stated, 2, "only the second version is carried forward");
            let items = older
                .as_object_mut()
                .and_then(|fields| fields.remove("items"))
                .unwrap_or_default();
            older["entries"] = items;
            serde_json::from_value(older).map_err(|error| error.to_string())
        }

        fn settled(mut self) -> Result<Self, String> {
            if self.title == "forbidden" {
                return Err("its title is one nobody may use".to_owned());
            }
            self.entries.dedup();
            Ok(self)
        }
    }

    #[test]
    fn recovering_transactions_preserve_unreadable_bytes_and_merge_latest_intents() {
        let directory = Directory::new("recovering-intents");
        let document = Document::<List>::at(directory.join("sites"));
        seeddesk_atomic_file::write(document.path(), b"unreadable original").unwrap();
        let apply = |label: &str| {
            document
                .update_recovering_waiting::<_, String>(|list| {
                    list.entries.push(label.to_owned());
                    Ok(())
                })
                .unwrap()
        };
        apply("first");
        apply("second");
        assert_eq!(
            document.load().unwrap().unwrap().entries,
            ["first", "second"]
        );
        assert_eq!(
            std::fs::read(directory.join("sites.unreadable")).unwrap(),
            b"unreadable original"
        );
    }

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Cache {
        #[serde(default)]
        said: String,
    }

    impl Saved for Cache {
        const FORMAT: Format = Format::versioned("schema", 1, 256).compact().expendable();
    }

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Settings {
        page: String,
    }

    impl Saved for Settings {
        const FORMAT: Format = Format::unversioned(64).compact();
    }

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Private {
        secret: String,
    }

    impl Saved for Private {
        const FORMAT: Format = Format::versioned("version", 1, 256).owner_only().synced();
    }

    #[cfg(feature = "test-support")]
    fn observed_syncs(
        operation: impl FnOnce(),
    ) -> Vec<(
        seeddesk_atomic_file::test_support::SyncKind,
        std::path::PathBuf,
    )> {
        use seeddesk_atomic_file::test_support::{with_sync, SyncKind};
        use std::cell::RefCell;
        use std::rc::Rc;
        let events = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&events);
        with_sync(
            move |kind, path| {
                let path = if kind == SyncKind::File {
                    // Observe the staged file's directory without relying on
                    // its generated name; the final mode precedes its sync.
                    assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
                    std::fs::canonicalize(path.parent().unwrap())?
                } else {
                    path.to_owned()
                };
                observed.borrow_mut().push((kind, path));
                Ok(())
            },
            operation,
        );
        Rc::try_unwrap(events).unwrap().into_inner()
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn synced_document_lock_preparation_and_direct_writes_flush_new_parents_once() {
        use seeddesk_atomic_file::test_support::SyncKind::{Directory as Dir, File};
        for direct in [false, true] {
            let directory = Directory::new("saved-sync");
            let root = std::fs::canonicalize(&directory.path).unwrap();
            let path = root.join("new/nested/document");
            let own = path.parent().unwrap().to_owned();
            let document = Document::<Private>::at(&path);
            let edit = Private {
                secret: "keep this edit".to_owned(),
            };
            let save = || {
                if direct {
                    super::write_whole(&path, &to_bytes(&edit).unwrap(), Private::FORMAT).unwrap();
                } else {
                    document.save(&edit).unwrap();
                }
            };
            assert_eq!(
                observed_syncs(save),
                [
                    (Dir, root.join("new")),
                    (Dir, root.clone()),
                    (File, own.clone()),
                    (Dir, own.clone()),
                ]
            );
            assert_eq!(observed_syncs(save), [(File, own.clone()), (Dir, own)]);
            assert_eq!(document.load().unwrap(), Some(edit));
        }

        let directory = Directory::new("saved-unsynced");
        let path = directory.join("new/nested/document");
        assert!(
            observed_syncs(|| Document::<List>::at(&path).save(&List::default()).unwrap())
                .is_empty()
        );
        assert!(
            observed_syncs(|| super::write_whole(&path, b"ordinary", List::FORMAT).unwrap())
                .is_empty()
        );
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn a_failed_parent_sync_refuses_lock_preparation_before_writing_the_edit() {
        use seeddesk_atomic_file::test_support::{with_sync, SyncKind};
        let directory = Directory::new("saved-sync-failure");
        let path = directory.join("new/nested/document");
        let document = Document::<Private>::at(&path);
        let edit = Private {
            secret: "still unsaved".to_owned(),
        };
        let error = with_sync(
            |kind, _| {
                assert_eq!(kind, SyncKind::Directory, "no staged file exists yet");
                Err(std::io::Error::other("directory sync refused"))
            },
            || document.save(&edit),
        )
        .unwrap_err();
        assert!(error.detail().contains("directory sync refused"));
        assert!(!path.exists());
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            0,
            "neither the lock file nor document was opened"
        );
        assert_eq!(edit.secret, "still unsaved");
        document.save(&edit).unwrap();
        assert_eq!(document.load().unwrap(), Some(edit));
    }

    /// Written as the oldest version that can hold it, the way a document a
    /// newer feature has not touched stays readable by the version before.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Graphs {
        #[serde(default)]
        graphs: Vec<u32>,
    }

    impl Saved for Graphs {
        const FORMAT: Format = Format::versioned("schema", 2, 256).reading_from(1);

        fn version_to_write(&self) -> u32 {
            if self.graphs.is_empty() {
                1
            } else {
                2
            }
        }
    }

    fn list(title: &str, entries: &[&str]) -> List {
        List {
            title: title.to_owned(),
            entries: entries.iter().map(|&entry| entry.to_owned()).collect(),
        }
    }

    fn written(document: &Document<impl Saved>) -> String {
        std::fs::read_to_string(document.path()).expect("the file")
    }

    fn names(directory: &Directory) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&directory.path)
            .expect("the directory")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name: &String| !name.ends_with(".write-lock"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_document_nobody_has_written_is_none_and_reading_it_writes_nothing() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        assert_eq!(document.load(), Ok(None));
        assert_eq!(document.load_or_default(), Ok(List::default()));
        assert!(names(&directory).is_empty());
    }

    #[test]
    fn what_was_saved_is_what_comes_back_with_its_version_stated_first() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(directory.join("nested"), "list.json");
        let saved = list("Shopping", &["milk", "eggs"]);
        document.save(&saved).expect("a save");
        let sidecar = document.write_lock_path().unwrap();
        assert_eq!(sidecar, directory.join("nested/list.json.write-lock"));
        assert!(sidecar.is_file());
        assert_eq!(document.load(), Ok(Some(saved)));
        assert_eq!(
            written(&document),
            "{\n  \"schema\": 3,\n  \"title\": \"Shopping\",\n  \"entries\": [\n    \"milk\",\n    \"eggs\"\n  ]\n}",
            "indented, with the type's own fields in its own order after the version"
        );
    }

    #[test]
    fn an_empty_document_still_states_its_version() {
        #[derive(Default, Serialize, Deserialize)]
        struct Nothing {}
        impl Saved for Nothing {
            const FORMAT: Format = Format::versioned("schema", 1, 64);
        }
        #[derive(Default, Serialize, Deserialize)]
        struct NothingCompact {}
        impl Saved for NothingCompact {
            const FORMAT: Format = Format::versioned("v", 7, 64).compact();
        }
        assert_eq!(
            to_bytes(&Nothing {}).expect("bytes"),
            b"{\n  \"schema\": 1\n}"
        );
        assert_eq!(to_bytes(&NothingCompact {}).expect("bytes"), b"{\"v\":7}");
        assert!(from_bytes::<Nothing>(b"{\n  \"schema\": 1\n}").is_ok());
    }

    #[test]
    fn a_compact_format_is_written_on_one_line() {
        assert_eq!(
            to_bytes(&Cache {
                said: "rain".to_owned()
            })
            .expect("bytes"),
            b"{\"schema\":1,\"said\":\"rain\"}"
        );
    }

    #[test]
    fn the_type_never_sees_its_version_so_it_needs_no_field_for_it() {
        // `List` denies fields it does not know, and still reads a document
        // whose version sits beside its own fields.
        let read: List =
            from_bytes(br#"{"title": "A", "schema": 3, "entries": []}"#).expect("a list");
        assert_eq!(read, list("A", &[]));
    }

    #[test]
    fn an_older_version_is_carried_forward_through_the_types_own_hook() {
        let read: List =
            from_bytes(br#"{"schema": 2, "title": "Old", "items": ["a", "b"]}"#).expect("a list");
        assert_eq!(read, list("Old", &["a", "b"]));
    }

    #[test]
    fn the_default_carry_forward_reads_an_older_version_as_the_newest_shape() {
        let read: Graphs = from_bytes(br#"{"schema": 1}"#).expect("graphs");
        assert_eq!(read, Graphs::default());
    }

    #[test]
    fn a_document_says_it_is_the_oldest_version_that_can_hold_it() {
        assert!(
            String::from_utf8(to_bytes(&Graphs::default()).expect("bytes"))
                .expect("text")
                .contains("\"schema\": 1")
        );
        assert!(
            String::from_utf8(to_bytes(&Graphs { graphs: vec![4] }).expect("bytes"))
                .expect("text")
                .contains("\"schema\": 2")
        );
    }

    #[test]
    fn a_version_the_format_does_not_write_is_refused_rather_than_written() {
        #[derive(Serialize, Deserialize)]
        struct Wrong {}
        impl Saved for Wrong {
            const FORMAT: Format = Format::versioned("schema", 2, 64).reading_from(1);
            fn version_to_write(&self) -> u32 {
                3
            }
        }
        assert!(to_bytes(&Wrong {}).is_err());
    }

    #[test]
    fn what_a_document_says_is_settled_and_can_be_refused() {
        let settled: List =
            from_bytes(br#"{"schema": 3, "entries": ["a", "a", "b"]}"#).expect("a list");
        assert_eq!(settled.entries, ["a", "b"]);
        assert_eq!(
            from_bytes::<List>(br#"{"schema": 3, "title": "forbidden"}"#),
            Err(Why::NotThisDocument(
                "its title is one nobody may use".to_owned()
            ))
        );
    }

    #[test]
    fn every_way_a_document_fails_is_the_one_answer() {
        assert_eq!(
            from_bytes::<List>(br#"{"schema": 4}"#),
            Err(Why::Newer {
                stated: 4,
                newest: 3
            })
        );
        assert_eq!(
            from_bytes::<List>(br#"{"schema": 1}"#),
            Err(Why::Older {
                stated: 1,
                oldest: 2
            })
        );
        assert_eq!(
            from_bytes::<List>(br#"{"title": "A"}"#),
            Err(Why::NoVersion)
        );
        assert_eq!(
            from_bytes::<List>(br#"{"schema": 99999999999}"#),
            Err(Why::Newer {
                stated: u32::MAX,
                newest: 3
            }),
            "a version past any number this app counts to is still a newer one"
        );
        for not_one in [
            &b"{ not json"[..],
            br#"[1, 2]"#,
            br#"{"schema": "three"}"#,
            br#"{"schema": -1}"#,
            br#"{"schema": 3, "colour": "red"}"#,
        ] {
            assert!(
                matches!(from_bytes::<List>(not_one), Err(Why::NotThisDocument(_))),
                "{}",
                String::from_utf8_lossy(not_one)
            );
        }
    }

    #[test]
    fn a_saved_document_reopens_past_its_former_limit() {
        let directory = Directory::new("saved-large");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        let list = List {
            title: "x".repeat(1024 * 1024),
            ..List::default()
        };
        document.save(&list).unwrap();
        assert_eq!(document.load().unwrap(), Some(list));
    }

    #[test]
    fn a_busy_whole_save_preserves_unreadable_bytes_until_retry() {
        let directory = Directory::new("saved-busy-recovery");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        let original = r#"{"schema":4,"title":"future"}"#;
        directory.write("list.json", original);
        let held = document.try_write_lock().unwrap().unwrap();
        assert_eq!(document.try_save(&list("Mine", &[])).unwrap(), None);
        assert_eq!(std::fs::read_to_string(document.path()).unwrap(), original);
        assert!(!directory.join("list.json.unreadable").exists());
        drop(held);
        assert_eq!(document.try_save(&list("Mine", &[])).unwrap(), Some(()));
        assert_eq!(document.load().unwrap(), Some(list("Mine", &[])));
        assert_eq!(
            std::fs::read_to_string(directory.join("list.json.unreadable")).unwrap(),
            original
        );
        document.try_save(&list("Next", &[])).unwrap().unwrap();
        assert!(!directory.join("list.json.unreadable-2").exists());
    }

    #[test]
    fn whole_save_refusals_are_errors_and_expendable_recovery_stays_expendable() {
        let directory = Directory::new("saved-try-save-refusal");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        let original = "{ broken";
        directory.write("list.json", original);
        std::fs::create_dir(directory.join("list.json.write-lock")).unwrap();
        assert!(document.try_save(&list("Mine", &[])).is_err());
        assert_eq!(std::fs::read_to_string(document.path()).unwrap(), original);
        assert!(!directory.join("list.json.unreadable").exists());
        let cache = Document::<Cache>::in_directory(&directory.path, "cache.json");
        directory.write("cache.json", "{ broken");
        assert_eq!(
            cache.try_save(&Cache { said: "sun".into() }).unwrap(),
            Some(())
        );
        assert!(!directory.join("cache.json.unreadable").exists());
    }

    #[test]
    fn a_newer_versions_document_is_set_aside_whole_rather_than_written_over() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        let newer = r#"{"schema": 4, "title": "From the future"}"#;
        directory.write("list.json", newer);
        let refusal = document.load().expect_err("a refusal");
        assert!(refusal.is_newer());
        assert_eq!(refusal.path(), document.path());

        document.save(&list("Mine", &[])).expect("a save");
        assert_eq!(document.load(), Ok(Some(list("Mine", &[]))));
        assert_eq!(names(&directory), ["list.json", "list.json.unreadable"]);
        assert_eq!(
            std::fs::read_to_string(directory.join("list.json.unreadable")).expect("set aside"),
            newer,
            "the newer version's document is exactly as it was"
        );
    }

    #[test]
    fn a_damaged_document_is_set_aside_beside_every_earlier_one() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        for damage in ["{ first", "{ second", "{ third"] {
            directory.write("list.json", damage);
            document.save(&list("Mine", &[])).expect("a save");
        }
        assert_eq!(
            names(&directory),
            [
                "list.json",
                "list.json.unreadable",
                "list.json.unreadable-2",
                "list.json.unreadable-3"
            ]
        );
        assert_eq!(
            std::fs::read_to_string(directory.join("list.json.unreadable-3")).expect("set aside"),
            "{ third"
        );
    }

    #[test]
    fn a_readable_document_is_simply_replaced() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        document.save(&list("One", &[])).expect("a save");
        document.save(&list("Two", &[])).expect("a save");
        assert_eq!(document.load(), Ok(Some(list("Two", &[]))));
        assert_eq!(
            names(&directory),
            ["list.json"],
            "and nothing is left beside it"
        );
    }

    #[test]
    fn an_expendable_cache_that_cannot_be_read_is_replaced_and_nothing_is_set_aside() {
        let directory = Directory::new("saved");
        let document = Document::<Cache>::in_directory(&directory.path, "cache.json");
        directory.write("cache.json", r#"{"schema": 9}"#);
        assert!(document.load().expect_err("a refusal").is_newer());
        let cache = Cache {
            said: "sun".to_owned(),
        };
        document.save(&cache).expect("a save");
        assert_eq!(document.load(), Ok(Some(cache)));
        assert_eq!(names(&directory), ["cache.json"]);
    }

    #[test]
    fn an_unversioned_document_keeps_the_shape_it_always_had() {
        let directory = Directory::new("saved");
        let document = Document::<Settings>::in_directory(&directory.path, "settings.json");
        directory.write("settings.json", r#"{"page":"https://example.org/"}"#);
        let read = document.load().expect("readable").expect("there");
        assert_eq!(read.page, "https://example.org/");
        document.save(&read).expect("a save");
        assert_eq!(written(&document), r#"{"page":"https://example.org/"}"#);
        directory.write("settings.json", r#"{"page":"x","schema":1}"#);
        assert!(matches!(
            document
                .load()
                .map_err(|unreadable| unreadable.why().clone()),
            Err(Why::NotThisDocument(_))
        ));
        directory.write("settings.json", "x".repeat(65));
        assert!(matches!(
            document.load().unwrap_err().why(),
            Why::NotThisDocument(_)
        ));
    }

    #[test]
    fn an_owner_only_document_is_private_in_a_private_directory() {
        let directory = Directory::new("saved");
        let inner = directory.join("mail");
        std::fs::create_dir(&inner).expect("a directory");
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o755))
            .expect("open it up");
        let document = Document::<Private>::in_directory(&inner, "secret.json");
        let private = Private {
            secret: "hunter2".to_owned(),
        };
        document.save(&private).expect("a save");
        let mode = |path: &std::path::Path| {
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(document.path()), 0o600);
        assert_eq!(
            mode(&inner),
            0o700,
            "an existing directory is made private too"
        );
        assert_eq!(document.load(), Ok(Some(private)));
        assert!(written(&document).contains("\"version\": 1"));
    }

    #[test]
    fn an_owner_only_save_makes_an_existing_document_and_its_directory_private() {
        let directory = Directory::new("saved");
        directory.write("secret.json", r#"{"version":1,"secret":"old"}"#);
        let document = Document::<Private>::in_directory(&directory.path, "secret.json");
        std::fs::set_permissions(document.path(), std::fs::Permissions::from_mode(0o644))
            .expect("a public file");
        std::fs::set_permissions(&directory.path, std::fs::Permissions::from_mode(0o755))
            .expect("a public directory");
        let private = Private {
            secret: "new secret".to_owned(),
        };

        document.save(&private).expect("a save");

        assert_eq!(document.load(), Ok(Some(private)));
        assert_eq!(
            std::fs::metadata(document.path())
                .expect("metadata")
                .permissions()
                .mode()
                & 0o7777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&directory.path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o7777,
            0o700
        );
        assert_eq!(names(&directory), ["secret.json"]);
    }

    #[test]
    fn a_change_is_applied_to_what_is_on_the_disk_now() {
        let directory = Directory::new("saved");
        let mine = Document::<List>::in_directory(&directory.path, "list.json");
        let theirs = mine.clone();
        let (written, ()) = mine
            .update(|list: &mut List| -> Result<(), String> {
                list.entries.push("milk".to_owned());
                Ok(())
            })
            .expect("a change");
        assert_eq!(written.entries, ["milk"]);
        theirs
            .update(|list: &mut List| -> Result<(), String> {
                list.entries.push("eggs".to_owned());
                Ok(())
            })
            .expect("the other window's change");
        let (written, count) = mine
            .update(|list: &mut List| -> Result<usize, String> {
                list.title = "Shopping".to_owned();
                Ok(list.entries.len())
            })
            .expect("a third change");
        assert_eq!(count, 2, "the other window's entry is here");
        assert_eq!(written, list("Shopping", &["milk", "eggs"]));
        assert_eq!(mine.load(), Ok(Some(written)));
    }

    #[test]
    fn a_refused_change_writes_nothing() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        let refused = document.update(|list: &mut List| -> Result<(), String> {
            list.title = "Never written".to_owned();
            Err("no".to_owned())
        });
        assert_eq!(refused, Err("no".to_owned()));
        assert!(names(&directory).is_empty());
    }

    #[test]
    fn a_document_that_cannot_be_read_refuses_a_change_and_stays_exactly_as_it_was() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        directory.write("list.json", r#"{"schema": 4000}"#);
        #[derive(Debug, PartialEq)]
        enum Failure {
            Unreadable(Unreadable),
            Unwritable(Unwritable),
        }
        impl From<Unreadable> for Failure {
            fn from(unreadable: Unreadable) -> Self {
                Self::Unreadable(unreadable)
            }
        }
        impl From<Unwritable> for Failure {
            fn from(unwritable: Unwritable) -> Self {
                Self::Unwritable(unwritable)
            }
        }
        let refused = document.update(|list: &mut List| -> Result<(), Failure> {
            list.title = "Mine".to_owned();
            Ok(())
        });
        assert!(
            matches!(refused, Err(Failure::Unreadable(ref unreadable)) if unreadable.is_newer())
        );
        assert_eq!(written(&document), r#"{"schema": 4000}"#);
        assert_eq!(names(&directory), ["list.json"]);
    }

    #[test]
    fn the_answers_read_as_sentences_naming_the_document() {
        let directory = Directory::new("saved");
        let document = Document::<List>::in_directory(&directory.path, "list.json");
        directory.write("list.json", r#"{"schema": 4}"#);
        let refusal = document.load().expect_err("a refusal").to_string();
        assert!(
            refusal.starts_with(&document.path().display().to_string()),
            "{refusal}"
        );
        assert!(refusal.contains("newer version"), "{refusal}");
        assert!(refusal.ends_with('.'), "{refusal}");
        let as_string: String = document.load().expect_err("a refusal").into();
        assert_eq!(as_string, refusal);
    }

    #[test]
    fn a_save_says_which_document_it_could_not_write() {
        let directory = Directory::new("saved");
        directory.write("blocked", "a file");
        let document = Document::<List>::in_directory(directory.join("blocked"), "list.json");
        let failure = document.save(&List::default()).expect_err("a failure");
        assert!(
            failure.to_string().contains("could not be written"),
            "{failure}"
        );
    }

    #[test]
    fn a_document_of_the_session_lies_in_the_apps_own_directory() {
        let home = crate::homes::Home::State;
        if let Some(document) = Document::<List>::of_session(home, "seeddesk-example", "list.json")
        {
            assert_eq!(
                document.path(),
                home.app_directory("seeddesk-example")
                    .expect("the same directory")
                    .join("list.json")
            );
        }
    }

    #[test]
    fn a_framed_document_begins_with_its_mark_and_ends_with_a_newline() {
        #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Flow {
            format: String,
        }
        impl Saved for Flow {
            const FORMAT: Format = Format::versioned("version", 2, 64)
                .reading_from(1)
                .preceded_by(b"FLOW\0\n")
                .ending_with_newline();
        }
        let flow = Flow {
            format: "flow".to_owned(),
        };
        let bytes = to_bytes(&flow).expect("bytes");
        assert_eq!(
            bytes,
            b"FLOW\0\n{\n  \"version\": 2,\n  \"format\": \"flow\"\n}\n"
        );
        assert_eq!(from_bytes::<Flow>(&bytes), Ok(flow));
        assert_eq!(
            from_bytes::<Flow>(br#"{"version": 2, "format": "flow"}"#),
            Err(Why::Unmarked),
            "the same JSON without its mark is not one of these"
        );
        assert!(from_bytes::<Flow>(b"FLOW\0\n{\"version\":1,\"format\":\"x\"}").is_ok());
    }

    #[test]
    fn a_file_that_is_not_json_is_written_with_the_same_care() {
        let directory = Directory::new("saved");
        let path = directory.join("private").join("sealed");
        super::write_whole(&path, b"\x00sealed", Private::FORMAT).expect("a write");
        assert_eq!(std::fs::read(&path).expect("the file"), b"\x00sealed");
        assert_eq!(
            std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn an_owner_only_whole_write_makes_an_existing_file_and_its_directory_private() {
        for synced in [false, true] {
            let directory = Directory::new("saved");
            let path = directory.join("sealed");
            directory.write("sealed", "old content");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                .expect("a public file");
            std::fs::set_permissions(&directory.path, std::fs::Permissions::from_mode(0o755))
                .expect("a public directory");
            let format = Format::unversioned(64).owner_only();
            let format = if synced { format.synced() } else { format };

            super::write_whole(&path, b"\x00sealed", format).expect("a write");

            assert_eq!(std::fs::read(&path).expect("the file"), b"\x00sealed");
            assert_eq!(
                std::fs::metadata(&path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o7777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&directory.path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o7777,
                0o700
            );
            assert_eq!(names(&directory), ["sealed"]);
        }
    }

    #[test]
    fn an_ordinary_whole_write_keeps_an_existing_files_mode() {
        for synced in [false, true] {
            let directory = Directory::new("saved");
            let path = directory.join("shared");
            directory.write("shared", "old content");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750))
                .expect("an existing mode");
            let format = Format::unversioned(64);
            let format = if synced { format.synced() } else { format };

            super::write_whole(&path, b"new content", format).expect("a write");

            assert_eq!(std::fs::read(&path).expect("the file"), b"new content");
            assert_eq!(
                std::fs::metadata(&path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o7777,
                0o750
            );
            assert_eq!(names(&directory), ["shared"]);
        }
    }

    #[test]
    fn the_format_says_what_it_writes_and_reads() {
        const FORMAT: Format = Format::versioned("schema", 3, 99).reading_from(1);
        assert_eq!(FORMAT.newest(), Some(3));
        assert_eq!(FORMAT.oldest(), Some(1));
        assert_eq!(FORMAT.version_key(), Some("schema"));
        assert_eq!(FORMAT.max_bytes(), u64::MAX);
        assert_eq!(Format::unversioned(5).newest(), None);
    }
}

#[cfg(test)]
#[path = "saved_tests.rs"]
mod bounded_tests;

#[cfg(test)]
#[path = "read_task_tests.rs"]
mod read_task_tests;

#[cfg(test)]
#[path = "saved_reads_tests.rs"]
mod reads_tests;

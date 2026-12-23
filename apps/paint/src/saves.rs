//! Writing the picture over its own file only while that file is still the one
//! this window last saw. Everything here runs on a worker.

use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use seeddesk_app_documents::document::save_order::Publication;
use seeddesk_app_documents::document::{Destination, SaveError};
use seeddesk_app_services::network_locations_protocol::SESSION_FILESYSTEMS_DIRECTORY;
use seeddesk_atomic_file::{PinnedReplacing, Replacing};

use crate::formats;
use crate::image::Image;
use crate::messages;

/// One version of a file: which file it is and when it last changed, and a
/// digest of what it holds for when only those facts moved (a backup linking
/// to it, a permission changed, a copy put back).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskSignature {
    device: u64,
    inode: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    digest: u64,
}

impl DiskSignature {
    fn new(metadata: &Metadata, digest: u64) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            length: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            digest,
        }
    }

    /// Read `file` through for its signature; nothing once `cancelled` says so.
    /// The facts are taken first, so a write during the reading leaves a
    /// signature the file no longer matches.
    pub fn of(file: &File, cancelled: &impl Fn() -> bool) -> io::Result<Option<Self>> {
        let metadata = file.metadata()?;
        Ok(digest_of(file, cancelled)?.map(|digest| Self::new(&metadata, digest)))
    }

    /// The signature `file` has now, when it still holds what this one was
    /// taken of.
    pub fn still(self, file: &File) -> io::Result<Option<Self>> {
        let now = Self::new(&file.metadata()?, self.digest);
        if now == self {
            return Ok(Some(now));
        }
        if now.length != self.length {
            return Ok(None);
        }
        Ok((digest_of(file, &|| false)? == Some(self.digest)).then_some(now))
    }
}

fn digest_of(mut file: &File, cancelled: &impl Fn() -> bool) -> io::Result<Option<u64>> {
    file.seek(SeekFrom::Start(0))?;
    let digest = digest(&mut file, cancelled);
    file.seek(SeekFrom::Start(0))?;
    digest
}

/// In whole chunks, so the same bytes answer the same however they arrive.
fn digest(source: &mut impl Read, cancelled: &impl Fn() -> bool) -> io::Result<Option<u64>> {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut chunk = Vec::with_capacity(DIGEST_CHUNK);
    loop {
        if cancelled() {
            return Ok(None);
        }
        chunk.clear();
        source.take(DIGEST_CHUNK as u64).read_to_end(&mut chunk)?;
        hasher.write(&chunk);
        if chunk.len() < DIGEST_CHUNK {
            return Ok(Some(hasher.finish()));
        }
    }
}
const DIGEST_CHUNK: usize = 64 * 1024;

/// The version of the document's file this window last opened, read again or
/// wrote, shared with the saves still on their way to it: one waiting behind
/// another expects what that one wrote. Only workers look inside, because a
/// save holds it for as long as its storage takes.
#[derive(Clone, Debug)]
pub struct Seen {
    path: PathBuf,
    signature: Arc<Mutex<Option<DiskSignature>>>,
}

/// What a look at the file found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Same(DiskSignature),
    Changed,
    /// Nothing stands there, or there is nothing to tell its version by.
    Nothing,
}

impl Seen {
    pub fn new(path: PathBuf, signature: Option<DiskSignature>) -> Self {
        Self {
            path,
            signature: Arc::new(Mutex::new(signature)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn hold(&self) -> MutexGuard<'_, Option<DiskSignature>> {
        self.signature
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the file is still the version seen. A save being written ends
    /// first, so this window's own write never looks like another program's.
    pub fn look(&self) -> Found {
        let held = self.hold();
        let Ok(Some(file)) = seeddesk_app_storage::saved::open_regular(&self.path) else {
            return Found::Nothing;
        };
        match held.map(|seen| seen.still(&file)) {
            Some(Ok(Some(now))) => Found::Same(now),
            Some(Ok(None)) => Found::Changed,
            Some(Err(_)) | None => Found::Nothing,
        }
    }
}

/// Why a picture was not written.
#[derive(Debug)]
pub enum Refusal {
    /// The file holds something this window has not seen.
    Changed,
    Failed(SaveError),
}
impl From<messages::Notice> for Refusal {
    fn from(notice: messages::Notice) -> Self {
        Self::Failed(notice.into_save_error())
    }
}

/// Write `image` to `destination`. Unless `over` says the person chose to
/// replace whatever stands there, a file other than the one in `seen` is left
/// alone. `false` when a newer save to the file took this one's place.
pub fn write(
    destination: &Destination,
    image: &Image,
    seen: &Seen,
    over: bool,
) -> Result<bool, Refusal> {
    let bytes = formats::encode(image)?;
    let path = destination.path();
    let mut held = seen.hold();
    let expected = held.filter(|_| !over && destination.publication() == Publication::Replace);
    let written = if keeps_no_private_stage(path) {
        write_staged(destination, &bytes, expected)
    } else {
        write_pinned(destination, &bytes, expected)
    };
    match written {
        Ok(Some(signature)) => {
            *held = signature;
            Ok(true)
        }
        Ok(None) => Ok(false),
        Err(error) if seeddesk_atomic_file::destination_changed(&error) => Err(Refusal::Changed),
        Err(error) => Err(messages::notice_or_detail(
            "{path} could not be written: {error}",
            &[
                ("path", &path.display().to_string()),
                ("error", &error.to_string()),
            ],
            "The picture file could not be written.",
            format!("{}\n{}", path.display(), error),
        )
        .into()),
    }
}

/// Nothing standing there is nothing to lose; anything else must be what was
/// `expected`, when that is known.
fn check(original: Option<&File>, expected: Option<DiskSignature>) -> io::Result<()> {
    match (original, expected) {
        (Some(file), Some(expected)) if expected.still(file)?.is_none() => {
            Err(io::Error::other(seeddesk_atomic_file::DestinationChanged))
        }
        _ => Ok(()),
    }
}

type Written = io::Result<Option<Option<DiskSignature>>>;

/// The file is checked through the descriptor publication compares again at the
/// moment of replacing, so nothing written there in between is lost.
fn write_pinned(
    destination: &Destination,
    bytes: &[u8],
    expected: Option<DiskSignature>,
) -> Written {
    let mut consent = None;
    loop {
        let mut stage = PinnedReplacing::create_exact(destination.path())?;
        check(stage.original_file(), expected)?;
        stage.write_all(bytes)?;
        let staged = stage.file().metadata()?;
        let agreed = consent.is_some();
        if let Some(change) = consent.take() {
            stage = stage.with_access_consent(change);
        }
        match destination.publish(stage) {
            Ok(None) => return Ok(None),
            Ok(Some(receipt)) => return Ok(Some(signature_of(&receipt.metadata, &staged, bytes))),
            // Another account's file in this person's folder becomes theirs
            // when they save it, as it does with any plain replacement. An
            // access list naming others is never dropped without a word.
            Err(error) => match seeddesk_atomic_file::access_change(&error) {
                Some(change) if !agreed && change.before.acl.is_none() => {
                    consent = Some(change.clone());
                }
                _ => return Err(error),
            },
        }
    }
}

/// [`write_pinned`] where no stage can be kept to this account: the check comes
/// last before the new file takes the place of the old one.
fn write_staged(
    destination: &Destination,
    bytes: &[u8],
    expected: Option<DiskSignature>,
) -> Written {
    let open = || {
        seeddesk_app_storage::saved::open_regular(destination.path())
            .map_err(|why| io::Error::other(why.to_string()))
    };
    let mut stage = Replacing::create_exact(destination.path())?;
    stage.write_all(bytes)?;
    let staged = stage.file().metadata()?;
    check(open()?.as_ref(), expected)?;
    if !destination.publish_staged(stage)? {
        return Ok(None);
    }
    Ok(Some(open()?.and_then(|file| {
        signature_of(&file.metadata().ok()?, &staged, bytes)
    })))
}

/// The signature of what was just published. A file already written into since
/// keeps the time of our own write, which it then no longer matches.
fn signature_of(published: &Metadata, staged: &Metadata, bytes: &[u8]) -> Option<DiskSignature> {
    use std::os::unix::fs::MetadataExt;
    let digest = digest(&mut &*bytes, &|| false).ok()??;
    Some(DiskSignature {
        length: bytes.len() as u64,
        modified: (staged.mtime(), staged.mtime_nsec()),
        ..DiskSignature::new(published, digest)
    })
}

/// The session's own network filesystems, and drives whose mount lets every
/// account change every file: a stage private to this account has no meaning
/// there, and preparing one is refused.
fn keeps_no_private_stage(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    if path.starts_with(SESSION_FILESYSTEMS_DIRECTORY) {
        return true;
    }
    path.parent()
        .and_then(|folder| File::open(folder).ok())
        .is_some_and(|folder| {
            matches!(
                seeddesk_atomic_file::Permissions::of(&folder),
                Ok(seeddesk_atomic_file::Permissions::SetByMount)
            ) && folder
                .metadata()
                .is_ok_and(|metadata| metadata.mode() & 0o022 != 0)
        })
}

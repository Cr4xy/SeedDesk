//! Per-file program picks for directly-executable types (Windows executables, JARs, AppImages)
//! without type-wide Always auto-launch, keyed by path plus one stat's dev/inode/size/mtime so
//! moved, copied, edited, or replaced files re-prompt.
//! Written only by the user's chooser under ~/.local/state/seeddesk, outside any sandboxed app's
//! view.

use seeddesk_core::base_directories;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

const RECORD: &str = "seeddesk/file-programs.json";

/// The most files remembered. The oldest pick is forgotten first.
const MAXIMUM_ENTRIES: usize = 512;

/// The most of the record read: far more than [`MAXIMUM_ENTRIES`] needs.
const MAXIMUM_RECORD_BYTES: u64 = 4 << 20;

const MAXIMUM_PATH_BYTES: usize = 4096;
const MAXIMUM_PROGRAM_BYTES: usize = 512;

/// One process changes the record at a time; the portal answers several open
/// requests at once, and two picks written together would lose one of them.
static WRITING: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileIdentity {
    device: u64,
    inode: u64,
    size: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
}

impl FileIdentity {
    pub fn of(metadata: &fs::Metadata) -> Option<Self> {
        metadata.is_file().then(|| Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: Vec<u8>,
    identity: FileIdentity,
    program: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    files: Vec<Entry>,
}

pub fn record_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| "This session names no home directory.".to_owned())?;
    // The home's own state directory, whatever `XDG_STATE_HOME` says in one
    // process or another: the opener that reads the record and the portal
    // that writes it must name the same file, and it is this directory that
    // no sandbox binds.
    Ok(home
        .join(base_directories::Home::State.default_below_home())
        .join(RECORD))
}

/// The program picked for the file at `path` while it was the file `identity`
/// names, if one was. `path` is the file's own resolved name.
pub fn remembered(path: &Path, identity: &FileIdentity) -> Option<String> {
    remembered_in(&record_path().ok()?, path, identity)
}

pub fn remembered_in(record: &Path, path: &Path, identity: &FileIdentity) -> Option<String> {
    let path = path.as_os_str().as_bytes();
    read(record)
        .files
        .into_iter()
        .find(|entry| entry.path == path && entry.identity == *identity)
        .map(|entry| entry.program)
}

/// Keeps `program` as the person's pick for the file at `path` while it is the
/// file `identity` names, in place of any earlier pick for that path.
/// Entries whose file is no longer there are forgotten at the same time.
pub fn remember(path: &Path, identity: &FileIdentity, program: &str) -> Result<(), String> {
    remember_in(&record_path()?, path, identity, program)
}

pub fn remember_in(
    record: &Path,
    path: &Path,
    identity: &FileIdentity,
    program: &str,
) -> Result<(), String> {
    let raw = path.as_os_str().as_bytes();
    if !path.is_absolute()
        || raw.len() > MAXIMUM_PATH_BYTES
        || program.is_empty()
        || program.len() > MAXIMUM_PROGRAM_BYTES
        || program.chars().any(char::is_control)
    {
        return Err("That file or program cannot be remembered.".into());
    }
    let _writing = WRITING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut kept = read(record);
    kept.files.retain(|entry| {
        entry.path != raw
            && !matches!(
                fs::symlink_metadata(Path::new(std::ffi::OsStr::from_bytes(&entry.path))),
                Err(error) if error.kind() == io::ErrorKind::NotFound
            )
    });
    kept.files.push(Entry {
        path: raw.to_vec(),
        identity: *identity,
        program: program.to_owned(),
    });
    let excess = kept.files.len().saturating_sub(MAXIMUM_ENTRIES);
    kept.files.drain(..excess);
    let bytes = serde_json::to_vec(&kept).map_err(|error| error.to_string())?;
    if let Some(directory) = record.parent() {
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    }
    seeddesk_atomic_file::write(record, bytes).map_err(|error| error.to_string())
}

/// The record as it stands. One that is missing, too large or unreadable
/// remembers nothing, so every file is asked about again.
fn read(record: &Path) -> Record {
    let Ok(file) = fs::File::open(record) else {
        return Record::default();
    };
    let mut bytes = Vec::new();
    if io::Read::read_to_end(
        &mut io::Read::take(file, MAXIMUM_RECORD_BYTES + 1),
        &mut bytes,
    )
    .is_err()
        || bytes.len() as u64 > MAXIMUM_RECORD_BYTES
    {
        return Record::default();
    }
    serde_json::from_slice(&bytes).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_of(path: &Path) -> FileIdentity {
        FileIdentity::of(&fs::metadata(path).unwrap()).unwrap()
    }

    #[test]
    fn a_pick_opens_that_file_until_it_is_replaced_edited_moved_or_copied() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("state/seeddesk/file-programs.json");
        let setup = directory.path().join("setup.exe");
        seeddesk_atomic_file::write(&setup, b"MZ first").unwrap();
        let first = identity_of(&setup);
        assert_eq!(remembered_in(&record, &setup, &first), None);

        remember_in(&record, &setup, &first, "wine.desktop").unwrap();
        assert_eq!(
            remembered_in(&record, &setup, &first).as_deref(),
            Some("wine.desktop")
        );

        seeddesk_atomic_file::write(&setup, b"MZ other").unwrap();
        let replaced = identity_of(&setup);
        assert_ne!(first, replaced);
        assert_eq!(remembered_in(&record, &setup, &replaced), None);

        let edited_identity = {
            use std::io::Write;
            let mut file = fs::OpenOptions::new().append(true).open(&setup).unwrap();
            file.write_all(b" and more").unwrap();
            identity_of(&setup)
        };
        assert_eq!(remembered_in(&record, &setup, &edited_identity), None);

        remember_in(&record, &setup, &edited_identity, "wine.desktop").unwrap();
        let copy = directory.path().join("copy.exe");
        fs::copy(&setup, &copy).unwrap();
        assert_eq!(remembered_in(&record, &copy, &identity_of(&copy)), None);

        let moved = directory.path().join("moved.exe");
        fs::rename(&setup, &moved).unwrap();
        assert_eq!(remembered_in(&record, &moved, &identity_of(&moved)), None);
    }

    #[test]
    fn a_new_pick_replaces_the_old_and_files_no_longer_there_are_forgotten() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("file-programs.json");
        let kept = directory.path().join("kept.jar");
        let gone = directory.path().join("gone.jar");
        seeddesk_atomic_file::write(&kept, b"PK kept").unwrap();
        seeddesk_atomic_file::write(&gone, b"PK gone").unwrap();
        let kept_identity = identity_of(&kept);
        remember_in(&record, &gone, &identity_of(&gone), "java.desktop").unwrap();
        remember_in(&record, &kept, &kept_identity, "java.desktop").unwrap();
        fs::remove_file(&gone).unwrap();

        remember_in(&record, &kept, &kept_identity, "other-java.desktop").unwrap();
        let files = read(&record).files;
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].path, kept.as_os_str().as_bytes());
        assert_eq!(files[0].program, "other-java.desktop");
    }

    #[test]
    fn an_unreadable_record_remembers_nothing_and_a_bad_entry_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("file-programs.json");
        let program = directory.path().join("tool.AppImage");
        seeddesk_atomic_file::write(&program, b"\x7fELF").unwrap();
        let identity = identity_of(&program);
        seeddesk_atomic_file::write(&record, b"not a record").unwrap();
        assert_eq!(remembered_in(&record, &program, &identity), None);

        assert!(remember_in(&record, Path::new("relative"), &identity, "a.desktop").is_err());
        assert!(remember_in(&record, &program, &identity, "").is_err());
        assert!(remember_in(&record, &program, &identity, "a\n.desktop").is_err());
        remember_in(&record, &program, &identity, "appimage.desktop").unwrap();
        assert_eq!(
            remembered_in(&record, &program, &identity).as_deref(),
            Some("appimage.desktop")
        );
    }

    #[test]
    fn the_oldest_pick_is_forgotten_beyond_the_bound() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("file-programs.json");
        let mut seeded = Record::default();
        for index in 0..=MAXIMUM_ENTRIES {
            let file = directory.path().join(format!("{index}.exe"));
            seeddesk_atomic_file::write(&file, b"MZ").unwrap();
            seeded.files.push(Entry {
                path: file.as_os_str().as_bytes().to_vec(),
                identity: identity_of(&file),
                program: "old.desktop".into(),
            });
        }
        let newest = seeded.files.pop().unwrap();
        seeddesk_atomic_file::write(&record, serde_json::to_vec(&seeded).unwrap()).unwrap();
        let path = PathBuf::from(std::ffi::OsString::from(std::ffi::OsStr::from_bytes(
            &newest.path,
        )));
        remember_in(&record, &path, &newest.identity, "wine.desktop").unwrap();
        let files = read(&record).files;
        assert_eq!(files.len(), MAXIMUM_ENTRIES);
        assert_ne!(
            files[0].path, seeded.files[0].path,
            "the oldest pick is forgotten"
        );
        assert_eq!(files.last().unwrap().program, "wine.desktop");
    }
}

//! Folding the unfinished SQLite journals of an archived chat's provider
//! databases back into those databases.
//!
//! A provider stopped without closing its databases leaves each one's
//! write-ahead journal (`-wal`) beside it; the next program to open the
//! database reads the journal as part of it. Folding it in is what SQLite
//! itself does when the last connection closes. It changes no row, so it is
//! done only where that can be shown, one database at a time:
//!
//! 1. A private copy of the database, its journal and its index (`-shm`) is
//!    made in a chat-level folder no provider sees, on the same filesystem,
//!    and read back to check it equals what was copied.
//! 2. The database's content is read through the copy: the schema and every
//!    table's rows in a stable order, digested, with `PRAGMA integrity_check`
//!    and the format fields (journal mode, page size, encoding, auto-vacuum,
//!    schema cookie, `user_version`, `application_id`). A manifest records it.
//! 3. The database file and its journal are opened once (`Held`), then the
//!    database in SQLite's exclusive locking mode with no busy wait, which
//!    SQLite refuses while any other connection, in any process, has it open;
//!    such a database is left for a later pass. The caller's claims already
//!    show the chat's provider has stopped. While the connection lives the
//!    files are read only through the held handles, never through another
//!    descriptor, whose closing would end the process's SQLite lock.
//! 4. Before anything is written, the original must still be, byte for byte,
//!    the database and journal that were copied, and read as recorded. If it
//!    is not, nothing is written, the copy is dropped and the database is left
//!    for a later pass.
//! 5. The journal is folded in with `wal_checkpoint(TRUNCATE)`, the one write;
//!    closing the connection writes nothing more, so the emptied journal and
//!    the index file stay where the provider left them. The content is read
//!    again through the same connection and must equal the record exactly and
//!    pass the integrity check; only then is the copy removed.
//! 6. On any difference or error the hashes of the database and journal as the
//!    fold left them are recorded durably, and the copy is put back under an
//!    exclusive lock, file by file, only over an original that is still what
//!    the fold left (or already the copy, after an interrupted restore). An
//!    original that is neither has changed since the fold: nothing more is
//!    moved and the copy stays in the fold folder.
//!
//! Whenever the database in place may lack something the kept copy holds,
//! the fold folder stays, a record beside it tells the person that the copy
//! must not be removed and how to compare and then rename it, and the chat is
//! neither restored nor started until they have renamed it. A fold folder that
//! cannot be emptied after the database was shown complete is moved aside, so
//! it never keeps a chat from being restored. A pass interrupted after step 2
//! is finished by the next one: it reads the original again and folds only
//! when it still equals the record; an interrupted restore is finished under
//! the same checks as step 6.

use super::{
    catalogs::{child, pinned},
    provider_caches::provider_models,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::{config::DbConfig, types::ValueRef, Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// Codex's logs_2.sqlite is intentionally omitted so it remains untouched.
const DATABASES: [(&str, &str); 5] = [
    ("codex:", "state_5.sqlite"),
    ("codex:", "thread_history_1.sqlite"),
    ("codex:", "queue_1.sqlite"),
    ("codex:", "goals_1.sqlite"),
    ("codex:", "memories_1.sqlite"),
];

/// The chat-level folder holding the one fold in progress.
pub(super) const FOLD_DIRECTORY: &str = ".seeddesk-journal-fold";
/// Written when a fold could not be shown lossless; the chat's provider state
/// is left alone while it exists.
pub(super) const FAILURE_RECORD: &str = ".seeddesk-journal-fold-failed";
/// A fold folder that could not be emptied after the database was shown
/// complete is moved aside under this prefix and a number.
const LEFTOVER_PREFIX: &str = ".seeddesk-journal-fold-leftover-";
/// At most this many leftover folders are numbered before a person is asked.
const MAX_LEFTOVERS: u32 = 100;
/// Prefix for user-renamed kept copies (lowest unused number chosen when writing the message so two
/// kept copies never collide); SeedDesk never touches these folders.
const KEPT_PREFIX: &str = ".seeddesk-journal-fold-kept-";
const COPY: &str = "database.sqlite";
const MANIFEST: &str = "manifest.json";
const MANIFEST_SCHEMA: u32 = 2;

/// A pass copies at most about this many database and journal bytes, and
/// always at least one database, so it holds a chat's claims briefly.
pub(super) const MAX_FOLD_BYTES_PER_PASS: u64 = 256 * 1024 * 1024;
/// The copy never takes a filesystem below this much free space.
const MIN_FREE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// The SQLite this was established against: it reads and checkpoints the
/// providers' files (written by SQLite 3.51) without changing their format.
const PINNED_SQLITE: i32 = 3_054_001;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Format {
    journal_mode: String,
    page_size: i64,
    encoding: String,
    auto_vacuum: i64,
    schema_version: i64,
    user_version: i64,
    application_id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Content {
    format: Format,
    rows: u64,
    sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    /// The copy is whole and recorded; the original may have been folded.
    Copied,
    Restoring,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    stage: Stage,
    model: String,
    database: String,
    content: Content,
    database_sha256: String,
    journal_sha256: String,
    /// The database and journal as the fold left them, recorded before a
    /// restore starts: a restore replaces only an original still in this state
    /// (or one it already put back).
    #[serde(default)]
    folded_database_sha256: Option<String>,
    #[serde(default)]
    folded_journal_sha256: Option<String>,
}

fn c_name(name: &str) -> Result<CString> {
    CString::new(name).context("database name holds a NUL byte")
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn entry_status(directory: &File, name: &CStr) -> Result<Option<libc::stat>> {
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            status.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).context("inspect a provider database file");
    }
    Ok(Some(unsafe { status.assume_init() }))
}

fn owned_regular(status: &libc::stat) -> bool {
    status.st_mode & libc::S_IFMT == libc::S_IFREG
        && status.st_uid == unsafe { libc::geteuid() }
        && status.st_nlink == 1
}

/// Open the regular file `name` in `directory` for reading, without waiting
/// and through no link: a provider state folder is the chat's to write.
fn read_at(directory: &File, name: &CStr) -> Result<File> {
    let (file, _) = seeddesk_core::beneath::open_regular_file_at(
        directory,
        Path::new(std::ffi::OsStr::from_bytes(name.to_bytes())),
    )
    .with_context(|| {
        format!(
            "open {} in a provider state folder",
            String::from_utf8_lossy(name.to_bytes())
        )
    })?;
    Ok(file)
}

fn create_at(directory: &File, name: &CStr) -> Result<File> {
    #[allow(clippy::disallowed_methods)]
    // host-open: O_CREAT | O_EXCL | O_NOFOLLOW makes a new file in the host-only fold folder, never opening an existing entry, so it cannot wait
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error()).with_context(|| {
            format!(
                "create {} in a journal fold folder",
                String::from_utf8_lossy(name.to_bytes())
            )
        });
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn unlink_at(directory: &File, name: &CStr, flags: libc::c_int) -> Result<()> {
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error).context("remove a journal fold file");
        }
    }
    Ok(())
}

fn rename_at(from: &File, old: &CStr, to: &File, new: &CStr) -> Result<()> {
    if unsafe { libc::renameat(from.as_raw_fd(), old.as_ptr(), to.as_raw_fd(), new.as_ptr()) } != 0
    {
        return Err(io::Error::last_os_error()).context("put a database copy back in place");
    }
    Ok(())
}

fn file_sha256(directory: &File, name: &CStr) -> Result<String> {
    let mut file = read_at(directory, name)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex(hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
    }
}

fn copy_checked(source: &File, name: &CStr, folder: &File, copy: &CStr) -> Result<String> {
    let mut input = read_at(source, name)?;
    let length = input.metadata()?.len();
    let mut output = create_at(folder, copy)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    let mut copied = 0u64;
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
        copied += read as u64;
    }
    output.sync_all()?;
    ensure!(
        copied == length && input.metadata()?.len() == length,
        "a provider database file changed while it was copied"
    );
    let digest = hex(hasher.finalize());
    ensure!(
        file_sha256(folder, copy)? == digest,
        "the safety copy of a provider database does not read back as written"
    );
    Ok(digest)
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn pragma_text(connection: &Connection, pragma: &str) -> Result<String> {
    Ok(connection.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))?)
}

fn pragma_number(connection: &Connection, pragma: &str) -> Result<i64> {
    Ok(connection.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))?)
}

fn integrity(connection: &Connection) -> Result<()> {
    let mut statement = connection.prepare("PRAGMA integrity_check")?;
    let findings = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        findings == ["ok"],
        "SQLite's integrity check found: {}",
        findings.join("; ")
    );
    Ok(())
}

fn hash_value(hasher: &mut Sha256, value: ValueRef<'_>) {
    match value {
        ValueRef::Null => hasher.update([0]),
        ValueRef::Integer(number) => {
            hasher.update([1]);
            hasher.update(number.to_be_bytes());
        }
        ValueRef::Real(number) => {
            hasher.update([2]);
            hasher.update(number.to_bits().to_be_bytes());
        }
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            hasher.update([if matches!(value, ValueRef::Text(_)) {
                3
            } else {
                4
            }]);
            hasher.update((bytes.len() as u64).to_be_bytes());
            hasher.update(bytes);
        }
    }
}

/// The database's logical content: its schema, then every stored table's rows
/// in key order. Virtual tables keep their rows in the shadow tables read here.
pub(super) fn content(connection: &Connection) -> Result<Content> {
    let format = Format {
        journal_mode: pragma_text(connection, "journal_mode")?,
        page_size: pragma_number(connection, "page_size")?,
        encoding: pragma_text(connection, "encoding")?,
        auto_vacuum: pragma_number(connection, "auto_vacuum")?,
        schema_version: pragma_number(connection, "schema_version")?,
        user_version: pragma_number(connection, "user_version")?,
        application_id: pragma_number(connection, "application_id")?,
    };
    let mut hasher = Sha256::new();
    let mut rows = 0u64;
    let mut schema = connection
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name")?;
    let mut entries = schema.query([])?;
    while let Some(entry) = entries.next()? {
        hasher.update(b"schema");
        for index in 0..4 {
            hash_value(&mut hasher, entry.get_ref(index)?);
        }
    }
    drop(entries);
    let mut list = connection.prepare(
        "SELECT name, wr FROM pragma_table_list WHERE schema = 'main' \
         AND type IN ('table', 'shadow') AND name NOT IN ('sqlite_schema', 'sqlite_temp_schema') \
         ORDER BY name",
    )?;
    let tables = list
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (table, without_rowid) in tables {
        let mut columns = connection.prepare("SELECT name, pk FROM pragma_table_info(?1)")?;
        let columns = columns
            .query_map([&table], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let order = if without_rowid != 0 {
            let mut key = columns
                .iter()
                .filter(|(_, position)| *position > 0)
                .collect::<Vec<_>>();
            key.sort_by_key(|(_, position)| *position);
            key.iter()
                .map(|(name, _)| quoted(name))
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            ["rowid", "_rowid_", "oid"]
                .into_iter()
                .find(|alias| {
                    !columns
                        .iter()
                        .any(|(name, _)| name.eq_ignore_ascii_case(alias))
                })
                .with_context(|| format!("table {table} hides every name of its row key"))?
                .to_owned()
        };
        ensure!(!order.is_empty(), "table {table} has no key to order by");
        hasher.update(b"table");
        hasher.update((table.len() as u64).to_be_bytes());
        hasher.update(table.as_bytes());
        let mut select = connection.prepare(&format!(
            "SELECT * FROM {} ORDER BY {order}",
            quoted(&table)
        ))?;
        let width = select.column_count();
        let mut cursor = select.query([])?;
        while let Some(row) = cursor.next()? {
            hasher.update(b"row");
            for index in 0..width {
                hash_value(&mut hasher, row.get_ref(index)?);
            }
            rows += 1;
        }
    }
    Ok(Content {
        format,
        rows,
        sha256: hex(hasher.finalize()),
    })
}

fn ensure_pinned_sqlite() -> Result<()> {
    ensure!(
        rusqlite::version_number() == PINNED_SQLITE,
        "folding provider journals requires the pinned SQLite 3.54.1, not {}",
        rusqlite::version()
    );
    Ok(())
}

/// Read the copy without writing its DB or journal; SQLite may rebuild `-shm`, which restore puts
/// back safely because `-shm` only mirrors the WAL and carries no content.
fn read_copy(path: &Path) -> Result<Content> {
    #[allow(clippy::disallowed_methods)]
    // host-open: reads the fold's own copy in the fold folder, which no sandbox mounts
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    connection.busy_timeout(Duration::ZERO)?;
    connection.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA query_only = ON;")?;
    integrity(&connection)?;
    content(&connection)
}

enum Exclusive {
    Held(Connection),
    InUse,
}

fn open_exclusive(path: &Path) -> Result<Exclusive> {
    #[allow(clippy::disallowed_methods)]
    // host-open: opens the original read-write after unfolded found it, its journal and its index plain files of this user's
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    connection.busy_timeout(Duration::ZERO)?;
    // Closing must not fold the journal by itself: only the checkpoint this
    // module asks for, after reading the database, may write it.
    ensure!(
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?,
        "SQLite would fold the journal when the connection closes"
    );
    let mode = pragma_text(&connection, "locking_mode = EXCLUSIVE")?;
    ensure!(mode == "exclusive", "SQLite kept locking mode {mode}");
    connection.execute_batch("PRAGMA trusted_schema = OFF;")?;
    match connection.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => {}
        Err(error)
            if matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            ) =>
        {
            return Ok(Exclusive::InUse)
        }
        Err(error) => return Err(error.into()),
    }
    let mode = pragma_text(&connection, "journal_mode")?;
    ensure!(
        mode == "wal",
        "the database is in journal mode {mode}, not wal"
    );
    Ok(Exclusive::Held(connection))
}

fn checkpoint(connection: &Connection) -> Result<Content> {
    #[cfg(test)]
    tests::count_checkpoint();
    let (busy, _, _): (i64, i64, i64) =
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    ensure!(busy == 0, "SQLite could not fold the whole journal in");
    integrity(connection)?;
    content(connection)
}

fn close(connection: Connection) -> Result<()> {
    connection
        .close()
        .map_err(|(_, error)| anyhow!(error))
        .context("close the provider database")
}

pub(super) fn refuse_after_failure(chat: &File) -> Result<()> {
    let name = c_name(FAILURE_RECORD)?;
    if entry_status(chat, &name)?.is_none() {
        return Ok(());
    }
    let mut text = String::new();
    read_at(chat, &name)?
        .take(16 * 1024)
        .read_to_string(&mut text)?;
    bail!("{}", text.trim())
}

pub(super) fn present(chat: &File) -> Result<bool> {
    if entry_status(chat, &c_name(FOLD_DIRECTORY)?)?.is_some() {
        return Ok(true);
    }
    for (model, directory) in provider_models(chat)? {
        for (_, database) in DATABASES
            .iter()
            .filter(|(provider, _)| model.starts_with(provider))
        {
            if unfolded(&directory, database)?.is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The sizes of a listed database and its non-empty journal, when both, and
/// its index when there is one, are plain files of this user's. Anything else
/// at those names is left alone.
fn unfolded(model: &File, database: &str) -> Result<Option<u64>> {
    let Some(journal) = entry_status(model, &c_name(&format!("{database}-wal"))?)? else {
        return Ok(None);
    };
    let Some(main) = entry_status(model, &c_name(database)?)? else {
        return Ok(None);
    };
    if !owned_regular(&journal) || !owned_regular(&main) || journal.st_size == 0 {
        return Ok(None);
    }
    if entry_status(model, &c_name(&format!("{database}-shm"))?)?
        .is_some_and(|index| !owned_regular(&index))
    {
        return Ok(None);
    }
    Ok(Some(main.st_size as u64 + journal.st_size as u64))
}

/// Fold journals of listed databases until about `budget` bytes were copied,
/// after finishing a fold an earlier pass left. Answers how many were folded.
pub(super) fn fold(chat: &File, chat_path: &Path, budget: u64) -> Result<usize> {
    if !present(chat)? {
        return Ok(0);
    }
    ensure_pinned_sqlite()?;
    refuse_after_failure(chat)?;
    let mut folded = 0;
    if child(chat, FOLD_DIRECTORY.as_ref(), true)?.is_some() {
        folded += recover(chat, chat_path)?;
    }
    let mut spent = 0;
    for (model, directory) in provider_models(chat)? {
        for (_, database) in DATABASES
            .iter()
            .filter(|(provider, _)| model.starts_with(provider))
        {
            if spent >= budget {
                return Ok(folded);
            }
            let Some(size) = unfolded(&directory, database)? else {
                continue;
            };
            spent += size;
            fold_one(chat, chat_path, &model, &directory, database)?;
            folded += 1;
        }
    }
    Ok(folded)
}

fn database_path(chat_path: &Path, model: &str, database: &str) -> PathBuf {
    chat_path.join(model).join(database)
}

fn write_manifest(folder: &Path, manifest: &Manifest) -> Result<()> {
    let mut stage = seeddesk_atomic_file::Replacing::create_exact(folder.join(MANIFEST))?;
    stage.write_all(&serde_json::to_vec_pretty(manifest)?)?;
    stage.commit_synced()?;
    Ok(())
}

fn read_manifest(folder: &File) -> Result<Option<Manifest>> {
    let name = c_name(MANIFEST)?;
    if entry_status(folder, &name)?.is_none() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    read_at(folder, &name)?
        .take(64 * 1024)
        .read_to_end(&mut bytes)?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).context("read the journal fold manifest")?;
    ensure!(
        manifest.schema == MANIFEST_SCHEMA,
        "the journal fold manifest has an unknown schema"
    );
    Ok(Some(manifest))
}

/// Remove the fold folder, whose files are all copies or the manifest. Every
/// caller has shown that the database in place is complete without them.
fn remove_fold_folder(chat: &File) -> Result<()> {
    if let Some(folder) = child(chat, FOLD_DIRECTORY.as_ref(), true)? {
        for entry in fs::read_dir(pinned(&folder))? {
            let entry = entry?;
            ensure!(
                entry.file_type()?.is_file(),
                "the journal fold folder holds something other than files"
            );
            unlink_at(
                &folder,
                &CString::new(entry.file_name().into_encoded_bytes())?,
                0,
            )?;
        }
        unlink_at(chat, &c_name(FOLD_DIRECTORY)?, libc::AT_REMOVEDIR)?;
        chat.sync_all()?;
    }
    Ok(())
}

/// Clear the fold folder once the database in place is shown complete. A
/// folder that cannot be emptied is moved aside, never left where it would
/// keep the chat from being restored, and the person is told where it went.
fn retire_fold_folder(chat: &File, chat_path: &Path, label: &str) -> Result<()> {
    let Err(error) = remove_fold_folder(chat) else {
        return Ok(());
    };
    let from = c_name(FOLD_DIRECTORY)?;
    let mut number = 1;
    let aside = loop {
        let name = format!("{LEFTOVER_PREFIX}{number}");
        let to = c_name(&name)?;
        let moved = unsafe {
            libc::renameat2(
                chat.as_raw_fd(),
                from.as_ptr(),
                chat.as_raw_fd(),
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if moved == 0 {
            break chat_path.join(name);
        }
        let failure = io::Error::last_os_error();
        if failure.kind() != io::ErrorKind::AlreadyExists || number >= MAX_LEFTOVERS {
            let failure = if failure.kind() == io::ErrorKind::AlreadyExists {
                format!("{MAX_LEFTOVERS} folders moved aside earlier already stand beside it")
            } else {
                failure.to_string()
            };
            return Err(record_failure(
                chat_path,
                format!(
                    "The journal of the provider database {label} was dealt with and the \
                     database in place is complete, but its fold folder {folder} held something \
                     unexpected ({error:#}) and could not be moved aside either ({failure}). \
                     Nothing in that folder is needed to restore or use this chat, but while it \
                     stands there this chat cannot be restored or started, its provider caches \
                     and journals are left alone, and every cleanup pass reports this. What you \
                     may do: look at the folder, then remove it, or move it to a name that does \
                     not begin with {FOLD_DIRECTORY}; then remove {record}, and the chat can be \
                     restored and the cleanup handles it again.",
                    folder = chat_path.join(FOLD_DIRECTORY).display(),
                    record = chat_path.join(FAILURE_RECORD).display(),
                ),
            ));
        }
        number += 1;
    };
    chat.sync_all()?;
    Err(record_failure(
        chat_path,
        format!(
            "The journal of the provider database {label} was dealt with and the database in \
             place is complete, but its fold folder held something unexpected ({error:#}), so \
             the folder was moved aside to {} instead of being removed. Nothing in it is needed \
             to restore or use this chat, which can be restored as usual. This chat's provider \
             caches and journals are left alone until a person has looked, and every cleanup \
             pass reports this; when you have looked at that folder you may remove it, and \
             removing {} lets the cleanup handle this chat again.",
            aside.display(),
            chat_path.join(FAILURE_RECORD).display()
        ),
    ))
}

/// Record a failure the reapers keep reporting, and stop touching this chat.
fn record_failure(chat_path: &Path, text: String) -> anyhow::Error {
    let written = (|| -> Result<()> {
        let mut stage =
            seeddesk_atomic_file::Replacing::create_exact(chat_path.join(FAILURE_RECORD))?;
        stage.write_all(text.as_bytes())?;
        stage.commit_synced()?;
        Ok(())
    })();
    match written {
        Ok(()) => anyhow!(text),
        Err(error) => anyhow!(
            "{text} (The record that keeps this chat alone could not be written ({error:#}); \
             the next cleanup pass finds the same and tries again.)"
        ),
    }
}

fn names(database: &str) -> Result<[(CString, CString); 3]> {
    Ok([
        (c_name(COPY)?, c_name(database)?),
        (
            c_name(&format!("{COPY}-wal"))?,
            c_name(&format!("{database}-wal"))?,
        ),
        (
            c_name(&format!("{COPY}-shm"))?,
            c_name(&format!("{database}-shm"))?,
        ),
    ])
}

/// Declare before and drop after Connection: POSIX fcntl locks are per-process and released if any
/// fd to the DB file is closed, so read only through these handles while locked.
struct Held {
    database: File,
    journal: File,
}

impl Held {
    fn open(directory: &File, main: &CStr, journal: &CStr) -> Result<Self> {
        Ok(Self {
            database: read_at(directory, main)?,
            journal: read_at(directory, journal)?,
        })
    }

    fn database_sha256(&self) -> Result<String> {
        held_sha256(&self.database)
    }

    fn journal_sha256(&self) -> Result<String> {
        held_sha256(&self.journal)
    }

    fn database_at(&self, directory: &File, main: &CStr) -> Result<bool> {
        same_file(&self.database, directory, main)
    }

    fn journal_at(&self, directory: &File, journal: &CStr) -> Result<bool> {
        same_file(&self.journal, directory, journal)
    }
}

/// Hash a held file from its start without moving or closing it.
fn held_sha256(file: &File) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    let mut offset = 0;
    loop {
        let read = file.read_at(&mut buffer, offset)?;
        if read == 0 {
            return Ok(hex(hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
        offset += read as u64;
    }
}

fn same_file(file: &File, directory: &File, name: &CStr) -> Result<bool> {
    let held = file.metadata()?;
    Ok(entry_status(directory, name)?
        .is_some_and(|status| status.st_dev == held.dev() && status.st_ino == held.ino()))
}

fn fold_one(
    chat: &File,
    chat_path: &Path,
    model: &str,
    directory: &File,
    database: &str,
) -> Result<()> {
    let label = format!("{model}/{database}");
    let folder_path = chat_path.join(FOLD_DIRECTORY);
    let folder_name = c_name(FOLD_DIRECTORY)?;
    if unsafe { libc::mkdirat(chat.as_raw_fd(), folder_name.as_ptr(), 0o700) } != 0 {
        return Err(io::Error::last_os_error()).context("create the journal fold folder");
    }
    let folder =
        child(chat, FOLD_DIRECTORY.as_ref(), true)?.context("the journal fold folder vanished")?;
    let [main, journal, index] = names(database)?;
    // Until (d) the original is only read, so leaving it alone means only
    // clearing the copies; `left` does that and adds what happened.
    let left = |error: anyhow::Error| -> anyhow::Error {
        match retire_fold_folder(chat, chat_path, &label) {
            Ok(()) => error.context(format!("{label} was left as it is")),
            Err(retiring) => retiring.context(format!("{label} was left as it is: {error:#}")),
        }
    };
    // (a) The private copy, on the same filesystem as the original. No SQLite
    // connection to the original exists yet, so opening it here is harmless.
    let copied = (|| -> Result<(String, String)> {
        let mut needed = MIN_FREE_BYTES;
        for (_, original) in [&main, &journal, &index] {
            if let Some(status) = entry_status(directory, original)? {
                needed += status.st_size as u64;
            }
        }
        let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        ensure!(
            unsafe { libc::fstatvfs(folder.as_raw_fd(), space.as_mut_ptr()) } == 0,
            "read the free space beside {label}: {}",
            io::Error::last_os_error()
        );
        let space = unsafe { space.assume_init() };
        ensure!(
            space.f_bavail.saturating_mul(space.f_frsize) >= needed,
            "not enough free disk space for a safety copy of {label}"
        );
        let main_sha = copy_checked(directory, &main.1, &folder, &main.0)?;
        let journal_sha = copy_checked(directory, &journal.1, &folder, &journal.0)?;
        if entry_status(directory, &index.1)?.is_some() {
            copy_checked(directory, &index.1, &folder, &index.0)?;
        }
        folder.sync_all()?;
        Ok((main_sha, journal_sha))
    })();
    let (database_sha256, journal_sha256) = match copied {
        Ok(hashes) => hashes,
        Err(error) => return Err(left(error)),
    };
    let recorded = match read_copy(&folder_path.join(COPY)) {
        Ok(content) => content,
        Err(error) => {
            if let Err(retiring) = retire_fold_folder(chat, chat_path, &label) {
                return Err(retiring.context(format!("{label} could not be read: {error:#}")));
            }
            return Err(record_failure(
                chat_path,
                format!(
                    "The provider database {label} could not be read safely ({error:#}), so its \
                     unfinished journal was not folded in and nothing of it was changed; the \
                     chat can be restored as usual. This chat's provider caches and journals are \
                     left alone from now on, and every cleanup pass reports this; removing {} \
                     allows another attempt.",
                    chat_path.join(FAILURE_RECORD).display()
                ),
            ));
        }
    };
    let mut manifest = Manifest {
        schema: MANIFEST_SCHEMA,
        stage: Stage::Copied,
        model: model.to_owned(),
        database: database.to_owned(),
        content: recorded,
        database_sha256,
        journal_sha256,
        folded_database_sha256: None,
        folded_journal_sha256: None,
    };
    write_manifest(&folder_path, &manifest)?;
    #[cfg(test)]
    tests::leave_unexpected_entry(&folder_path);
    #[cfg(test)]
    if tests::stop_at(tests::Point::AfterRecord) {
        bail!(tests::SIMULATED_STOP);
    }
    #[cfg(test)]
    tests::write_before_lock(&database_path(chat_path, model, database));
    let path = database_path(chat_path, model, database);
    if rollback_journal_present(directory, database)? {
        return Err(left(anyhow!(
            "a rollback journal (-journal) stands beside it, which only another writer leaves"
        )));
    }
    // Opened before the connection and declared before it, so it is dropped
    // after it on every path.
    let held = match Held::open(directory, &main.1, &journal.1) {
        Ok(held) => held,
        Err(error) => return Err(left(error)),
    };
    let connection = match open_exclusive(&path) {
        Ok(Exclusive::Held(connection)) => connection,
        Ok(Exclusive::InUse) => {
            return Err(left(anyhow!(
                "it is open in another program, so its journal is left for a later pass"
            )))
        }
        // With no -journal present, opening in exclusive mode reads -wal into memory without
        // writing DB or -shm.
        Err(error) => return Err(left(error)),
    };
    let unchanged = (|| -> Result<bool> {
        if !held.database_at(directory, &main.1)? || !held.journal_at(directory, &journal.1)? {
            return Ok(false);
        }
        let database_unchanged = held.database_sha256()? == manifest.database_sha256;
        #[cfg(test)]
        tests::probe(&path, "after hashing the database");
        if !database_unchanged || held.journal_sha256()? != manifest.journal_sha256 {
            return Ok(false);
        }
        integrity(&connection)?;
        Ok(content(&connection)? == manifest.content)
    })();
    if !matches!(unchanged, Ok(true)) {
        // Nothing was written, and closing writes nothing either.
        let closed = close(connection);
        drop(held);
        let error = match (unchanged, closed) {
            (Err(error), _) | (Ok(_), Err(error)) => error,
            (Ok(_), Ok(())) => anyhow!(
                "it changed after its safety copy was taken, so nothing was written to it and \
                 the copy was dropped; it is left for a later pass"
            ),
        };
        return Err(left(error));
    }
    #[cfg(test)]
    tests::probe(&path, "before the checkpoint");
    let verified = checkpoint(&connection).and_then(|after| {
        #[cfg(test)]
        let after = tests::after_fold(&connection, after)?;
        ensure!(
            after == manifest.content,
            "its content after folding differs from the record taken before"
        );
        Ok(())
    });
    #[cfg(test)]
    tests::probe(&path, "after the checkpoint");
    #[cfg(test)]
    if verified.is_ok() && tests::stop_at(tests::Point::AfterFold) {
        // A stopped process closes nothing; this close writes nothing either.
        drop(connection);
        drop(held);
        bail!(tests::SIMULATED_STOP);
    }
    // The database and journal as this fold left them, read through the held
    // handles while the lock is still held, so that a restore can tell the
    // fold's own write from any later one.
    let folded = verified.is_err().then(|| -> Result<(String, String)> {
        ensure!(
            held.database_at(directory, &main.1)? && held.journal_at(directory, &journal.1)?,
            "the database is no longer the file the fold held"
        );
        Ok((held.database_sha256()?, held.journal_sha256()?))
    });
    let closed = close(connection);
    drop(held);
    let (Err(error), Some(folded)) = (verified, folded) else {
        // (e) Verified under the lock; closing writes nothing, so a failed
        // close changes nothing either. Only now does the copy go.
        retire_fold_folder(chat, chat_path, &label)?;
        return closed;
    };
    let why = format!("{error:#}");
    match folded {
        Ok((database, journal)) => {
            manifest.stage = Stage::Restoring;
            manifest.folded_database_sha256 = Some(database);
            manifest.folded_journal_sha256 = Some(journal);
            write_manifest(&folder_path, &manifest)?;
            Err(restore(
                chat, chat_path, &folder, directory, &manifest, &why,
            ))
        }
        Err(reading) => Err(record_failure(
            chat_path,
            look_at_both(
                chat,
                chat_path,
                &label,
                &format!(
                    "The unfinished journal of the provider database {label} could not be \
                     folded in safely ({why}), and the database as the fold left it could not \
                     be read under the fold's lock ({reading:#}), so the copy was not put back."
                ),
                Some(directory),
                Some(&manifest),
            ),
        )),
    }
}

/// A rollback journal beside a database is rolled back by the next opener,
/// which writes. The providers' databases use write-ahead journals, so one
/// there was left by some other writer, and the database is left alone.
fn rollback_journal_present(directory: &File, database: &str) -> Result<bool> {
    Ok(entry_status(directory, &c_name(&format!("{database}-journal"))?)?.is_some())
}

fn kept_copy(chat: &File, chat_path: &Path) -> String {
    let folder = chat_path.join(FOLD_DIRECTORY);
    let size = (|| -> Result<u64> {
        let directory =
            child(chat, FOLD_DIRECTORY.as_ref(), true)?.context("the copy folder is gone")?;
        let mut bytes = 0;
        for entry in fs::read_dir(pinned(&directory))? {
            bytes += entry?.metadata()?.len();
        }
        Ok(bytes)
    })();
    match size {
        Ok(bytes) => format!(
            "{} ({:.1} MiB)",
            folder.display(),
            bytes as f64 / (1024.0 * 1024.0)
        ),
        Err(_) => format!("{} (size unknown)", folder.display()),
    }
}

/// Find lowest unused `KEPT_PREFIX` name up to `MAX_LEFTOVERS`. A lookup failure stops the search
/// rather than failing so the failure record is still written.
fn unused_kept_name(chat: &File, chat_path: &Path) -> Result<PathBuf> {
    for number in 1..=MAX_LEFTOVERS {
        let name = format!("{KEPT_PREFIX}{number}");
        let status = c_name(&name).and_then(|leaf| entry_status(chat, &leaf));
        #[cfg(test)]
        let status = tests::kept_lookup(status);
        if status?.is_none() {
            return Ok(chat_path.join(name));
        }
    }
    bail!("the first {MAX_LEFTOVERS} such names are taken already")
}

fn mebibytes(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// Describe fold folder contents, restored files, and pre-fold state. Must be called with no SQLite
/// connection open so in-place files can be read by name.
fn describe_copy(
    chat: &File,
    chat_path: &Path,
    model: Option<&File>,
    manifest: Option<&Manifest>,
) -> String {
    let folder_path = chat_path.join(FOLD_DIRECTORY);
    let Ok(Some(folder)) = child(chat, FOLD_DIRECTORY.as_ref(), true) else {
        return format!("The folder {} cannot be read.", folder_path.display());
    };
    let size = |directory: &File, name: &CStr| {
        entry_status(directory, name)
            .ok()
            .flatten()
            .map(|status| status.st_size as u64)
    };
    let mut held = Vec::new();
    if let Ok(entries) = fs::read_dir(pinned(&folder)) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name != MANIFEST {
                let bytes = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                held.push(format!("{name} ({})", mebibytes(bytes)));
            }
        }
    }
    held.sort();
    let listing = if held.is_empty() {
        "no copied file, only its record".to_owned()
    } else {
        held.join(", ")
    };
    let mut text = format!("The folder {} now holds {listing}.", folder_path.display());
    let (Some(model), Some(manifest), Ok([main, journal, _])) = (
        model,
        manifest,
        names(manifest.map_or("", |m| m.database.as_str())),
    ) else {
        text.push_str(
            " Which database it belongs to cannot be told from its record, so which files make \
             up the state from before the fold is not known.",
        );
        return text;
    };
    let in_folder =
        |names: &(CString, CString)| entry_status(&folder, &names.0).ok().flatten().is_some();
    let place =
        |names: &(CString, CString)| String::from_utf8_lossy(names.1.to_bytes()).into_owned();
    // A file the restore moved back is the copy's only while it hashes so.
    let unchanged = |names: &(CString, CString), copied: &str| {
        file_sha256(model, &names.1).is_ok_and(|now| now == copied)
    };
    let in_place =
        |names: &(CString, CString)| size(model, &names.1).map_or("missing".to_owned(), mebibytes);
    let database_size = size(&folder, &main.0).map_or("missing".to_owned(), mebibytes);
    let journal_size = size(&folder, &journal.0).map_or("missing".to_owned(), mebibytes);
    let sentence = match (in_folder(&main), in_folder(&journal)) {
        (true, true) => format!(
            " The complete state from before the fold is {COPY} together with {COPY}-wal, both \
             in that folder ({database_size} and {journal_size})."
        ),
        (true, false) if unchanged(&journal, &manifest.journal_sha256) => format!(
            " Its journal was already put back in place as {} ({}) and is still exactly the \
             journal from before the fold, so the complete state from before the fold is {COPY} \
             in that folder ({database_size}) together with {} in place.",
            place(&journal),
            in_place(&journal),
            place(&journal)
        ),
        (true, false) => format!(
            " Its journal was already put back in place as {} and has changed since ({} now), \
             so the state from before the fold no longer exists as files of its own: {COPY} in \
             that folder ({database_size}) is the database from before the fold, and its journal \
             was continued in place.",
            place(&journal),
            in_place(&journal)
        ),
        (false, _) => {
            let both = unchanged(&main, &manifest.database_sha256)
                && unchanged(&journal, &manifest.journal_sha256);
            format!(
                " Both copied files were already put back in place, as {} ({}) and {} ({}), \
                 which {}.",
                place(&main),
                in_place(&main),
                place(&journal),
                in_place(&journal),
                if both {
                    "are still exactly the state from before the fold"
                } else {
                    "have changed since, so the state from before the fold no longer exists as \
                     files of its own"
                }
            )
        }
    };
    text.push_str(&sentence);
    text
}

/// What the person is told when the database in place may lack something the
/// kept pre-fold copy holds. The fold folder stays where it is, so the chat is
/// neither restored nor started until a person has acted as this says.
fn look_at_both(
    chat: &File,
    chat_path: &Path,
    label: &str,
    happened: &str,
    model: Option<&File>,
    manifest: Option<&Manifest>,
) -> String {
    format!(
        "{happened} {described} What the fold copied before it ran is kept at {copy}. That copy \
         may hold conversation the database in place ({label}) lacks, so it must not be \
         removed; the database in place may in turn hold work done after the fold. Until a \
         person has looked, this chat cannot be restored or started, its provider caches and \
         journals are left alone, and every cleanup pass reports this. What you may do: \
         compare the files described above (all SQLite files) with the database in place, and \
         bring into the database in place whatever you want from them, or leave it as it is. \
         {rename}: SeedDesk never touches a folder by such a name, so the copy stays there, and \
         the chat can then be restored with the database in place. Removing {record} after that lets the cleanup handle this \
         chat's caches and journals again.",
        described = describe_copy(chat, chat_path, model, manifest),
        copy = kept_copy(chat, chat_path),
        rename = match unused_kept_name(chat, chat_path) {
            Ok(kept) => format!(
                "Then rename the folder {} to a new name, such as {}",
                chat_path.join(FOLD_DIRECTORY).display(),
                kept.display()
            ),
            Err(why) => format!(
                "Then rename the folder {} to a new name beginning with {KEPT_PREFIX} at which \
                 nothing stands yet (no name could be suggested: {why:#})",
                chat_path.join(FOLD_DIRECTORY).display()
            ),
        },
        record = chat_path.join(FAILURE_RECORD).display(),
    )
}

enum Restored {
    Done,
    /// Another connection has the database open; nothing was moved.
    InUse,
    /// The database changed after the fold; nothing more was moved.
    Changed(String),
}

/// Whether the original, which now hashes to `now`, may be replaced by its
/// copy: it must be what the fold left, or already the copy (an interrupted
/// restore moved it). Answers why not, when it may not.
fn replaceable(
    folder: &File,
    names: &(CString, CString),
    now: &str,
    copied: &str,
    folded: Option<&str>,
) -> Result<Option<String>> {
    let (copy, original) = names;
    let name = String::from_utf8_lossy(original.to_bytes()).into_owned();
    if entry_status(folder, copy)?.is_some() {
        // The copy is another file; no connection to it exists.
        ensure!(
            file_sha256(folder, copy)? == copied,
            "the safety copy of {name} no longer reads as it was taken"
        );
        if now == copied || folded == Some(now) {
            return Ok(None);
        }
        return Ok(Some(format!("{name} is no longer what the fold left")));
    }
    if now == copied {
        return Ok(None);
    }
    Ok(Some(format!("{name} was put back and has changed since")))
}

/// Put the copy back over the original, undoing only the fold's own write.
fn restore(
    chat: &File,
    chat_path: &Path,
    folder: &File,
    directory: &File,
    manifest: &Manifest,
    why: &str,
) -> anyhow::Error {
    let label = format!("{}/{}", manifest.model, manifest.database);
    #[cfg(test)]
    let stop_during = tests::stop_at(tests::Point::DuringRestore);
    let restored = (|| -> Result<Restored> {
        let [main, journal, index] = names(&manifest.database)?;
        if rollback_journal_present(directory, &manifest.database)? {
            return Ok(Restored::Changed(
                "a rollback journal (-journal) now stands beside it".to_owned(),
            ));
        }
        for names in [&main, &journal] {
            if !entry_status(directory, &names.1)?.is_some_and(|status| owned_regular(&status)) {
                return Ok(Restored::Changed(format!(
                    "{} is missing or not a plain file",
                    String::from_utf8_lossy(names.1.to_bytes())
                )));
            }
        }
        // Opened before the connection, dropped after it (see `Held`).
        let held = Held::open(directory, &main.1, &journal.1)?;
        // Database must be renamed last so concurrent openers block on the exclusive lock until the
        // journal is in place.
        let path = database_path(chat_path, &manifest.model, &manifest.database);
        let connection = match open_exclusive(&path)? {
            Exclusive::Held(connection) => connection,
            Exclusive::InUse => return Ok(Restored::InUse),
        };
        if !held.database_at(directory, &main.1)? || !held.journal_at(directory, &journal.1)? {
            close(connection)?;
            return Ok(Restored::Changed(
                "the database or its journal was replaced while it was being opened".to_owned(),
            ));
        }
        let database_now = held.database_sha256()?;
        let journal_now = held.journal_sha256()?;
        // Nothing moves unless both originals may be replaced.
        for (names, now, copied, folded) in [
            (
                &main,
                &database_now,
                &manifest.database_sha256,
                &manifest.folded_database_sha256,
            ),
            (
                &journal,
                &journal_now,
                &manifest.journal_sha256,
                &manifest.folded_journal_sha256,
            ),
        ] {
            if let Some(reason) = replaceable(folder, names, now, copied, folded.as_deref())? {
                close(connection)?;
                return Ok(Restored::Changed(reason));
            }
        }
        #[cfg(test)]
        tests::probe(&path, "restore: after the hashes");
        // A test stops the restore after its first rename, as a killed
        // process would.
        #[cfg(test)]
        let stop_after_rename = || -> Result<()> {
            ensure!(!stop_during, tests::SIMULATED_STOP);
            Ok(())
        };
        if entry_status(folder, &index.0)?.is_some() {
            #[cfg(test)]
            tests::probe(&path, "restore: before the index rename");
            rename_at(folder, &index.0, directory, &index.1)?;
            #[cfg(test)]
            stop_after_rename()?;
        }
        if entry_status(folder, &journal.0)?.is_some() {
            // Checked again, through the held handle, just before it is replaced.
            let now = held.journal_sha256()?;
            let reason = if held.journal_at(directory, &journal.1)? {
                replaceable(
                    folder,
                    &journal,
                    &now,
                    &manifest.journal_sha256,
                    manifest.folded_journal_sha256.as_deref(),
                )?
            } else {
                Some("the journal was replaced during the restore".to_owned())
            };
            if let Some(reason) = reason {
                close(connection)?;
                return Ok(Restored::Changed(reason));
            }
            #[cfg(test)]
            tests::probe(&path, "restore: before the journal rename");
            rename_at(folder, &journal.0, directory, &journal.1)?;
            #[cfg(test)]
            stop_after_rename()?;
        }
        if entry_status(folder, &main.0)?.is_some() {
            let now = held.database_sha256()?;
            let reason = if held.database_at(directory, &main.1)? {
                replaceable(
                    folder,
                    &main,
                    &now,
                    &manifest.database_sha256,
                    manifest.folded_database_sha256.as_deref(),
                )?
            } else {
                Some("the database was replaced during the restore".to_owned())
            };
            if let Some(reason) = reason {
                close(connection)?;
                return Ok(Restored::Changed(reason));
            }
            #[cfg(test)]
            tests::probe(&path, "restore: before the database rename");
            rename_at(folder, &main.0, directory, &main.1)?;
            #[cfg(test)]
            stop_after_rename()?;
        }
        directory.sync_all()?;
        // The connection holds the replaced original; closing it writes
        // nothing. Only after it and the held handles are closed are the
        // files read again by name.
        close(connection)?;
        drop(held);
        ensure!(
            file_sha256(directory, &main.1)? == manifest.database_sha256
                && file_sha256(directory, &journal.1)? == manifest.journal_sha256,
            "the database put back does not read as its copy"
        );
        Ok(Restored::Done)
    })();
    #[cfg(test)]
    if stop_during {
        return anyhow!(tests::SIMULATED_STOP);
    }
    match restored {
        Ok(Restored::Done) => {
            if let Err(retiring) = retire_fold_folder(chat, chat_path, &label) {
                return retiring.context(format!(
                    "the journal of {label} could not be folded in safely ({why}), and the \
                     database and its journal were put back exactly as they were"
                ));
            }
            record_failure(
                chat_path,
                format!(
                    "The unfinished journal of the provider database {label} could not be folded \
                     in safely ({why}). The database and its journal were put back exactly as \
                     they were before the fold, so nothing is lost, and the chat can be restored \
                     as usual. This chat's provider caches and journals are left alone from now \
                     on, and every cleanup pass reports this; removing {} lets the cleanup try \
                     again.",
                    chat_path.join(FAILURE_RECORD).display()
                ),
            )
        }
        Ok(Restored::InUse) => anyhow!(
            "The unfinished journal of the provider database {label} could not be folded in \
             safely ({why}), and the database is open in another program, so putting its safety \
             copy back waits for the next cleanup pass. Nothing was moved; the copy stays at {}, \
             and the chat stays archived until that pass has put it back or reported here what \
             a person must look at.",
            kept_copy(chat, chat_path)
        ),
        Ok(Restored::Changed(reason)) => record_failure(
            chat_path,
            look_at_both(
                chat,
                chat_path,
                &label,
                &format!(
                    "The unfinished journal of the provider database {label} could not be folded \
                     in safely ({why}), and the database changed after the fold ({reason}), so \
                     the copy was not put back over it and nothing more was moved."
                ),
                Some(directory),
                Some(manifest),
            ),
        ),
        Err(error) => record_failure(
            chat_path,
            look_at_both(
                chat,
                chat_path,
                &label,
                &format!(
                    "The unfinished journal of the provider database {label} could not be folded \
                     in safely ({why}), and putting its copy back stopped with an error \
                     ({error:#}), so it may be only partly put back. (Removing {} without \
                     renaming the folder lets the next cleanup pass try putting the copy back \
                     again; it replaces only files still as the fold left them.)",
                    chat_path.join(FAILURE_RECORD).display()
                ),
                Some(directory),
                Some(manifest),
            ),
        ),
    }
}

/// Finish an interrupted fold: complete it if the original still matches recorded state, resume
/// restore under normal checks, or keep the copy and keep the chat archived until inspected.
fn recover(chat: &File, chat_path: &Path) -> Result<usize> {
    let folder =
        child(chat, FOLD_DIRECTORY.as_ref(), true)?.context("the journal fold folder vanished")?;
    let unknown = "the provider database its record names";
    let manifest = match read_manifest(&folder) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => {
            // Stopped while copying: the original was only read.
            retire_fold_folder(chat, chat_path, "one of this chat's provider databases")?;
            return Ok(0);
        }
        Err(error) => {
            return Err(record_failure(
                chat_path,
                look_at_both(
                    chat,
                    chat_path,
                    unknown,
                    &format!(
                        "An earlier cleanup pass left a journal fold whose record cannot be read \
                         ({error:#}), so it is not known whether that database was folded."
                    ),
                    None,
                    None,
                ),
            ))
        }
    };
    let label = format!("{}/{}", manifest.model, manifest.database);
    let stranded = |what: String, model: Option<&File>| -> anyhow::Error {
        record_failure(
            chat_path,
            look_at_both(
                chat,
                chat_path,
                &label,
                &format!(
                    "An earlier cleanup pass stopped while folding the journal of the provider \
                     database {label}, and {what}."
                ),
                model,
                Some(&manifest),
            ),
        )
    };
    if !(manifest.model.starts_with("codex:")
        && !manifest.model.contains('/')
        && DATABASES.iter().any(|(_, name)| *name == manifest.database))
    {
        return Err(stranded(
            "its record names a database this cleanup does not fold".to_owned(),
            None,
        ));
    }
    let directory = match child(chat, manifest.model.as_ref(), true) {
        Ok(Some(directory)) => directory,
        Ok(None) => {
            return Err(stranded(
                format!("its model folder {} is gone", manifest.model),
                None,
            ))
        }
        Err(error) => {
            return Err(stranded(
                format!(
                    "its model folder {} cannot be opened ({error:#})",
                    manifest.model
                ),
                None,
            ))
        }
    };
    if manifest.stage == Stage::Restoring {
        return Err(restore(
            chat,
            chat_path,
            &folder,
            &directory,
            &manifest,
            "an earlier pass found the fold could not be shown lossless and stopped while \
             putting the copy back",
        ));
    }
    if rollback_journal_present(&directory, &manifest.database)? {
        return Err(stranded(
            "a rollback journal (-journal) now stands beside it, which only another writer \
             leaves, so nothing was opened or moved"
                .to_owned(),
            Some(&directory),
        ));
    }
    let [main, journal, _] = names(&manifest.database)?;
    // Opened before the connection, dropped after it (see `Held`).
    let held = match Held::open(&directory, &main.1, &journal.1) {
        Ok(held) => held,
        Err(error) => {
            return Err(stranded(
                format!("the database or its journal cannot be opened ({error:#})"),
                Some(&directory),
            ))
        }
    };
    let path = database_path(chat_path, &manifest.model, &manifest.database);
    let connection = match open_exclusive(&path)? {
        Exclusive::Held(connection) => connection,
        Exclusive::InUse => bail!(
            "{label} is open in another program, so an unfinished journal fold waits for the \
             next cleanup pass"
        ),
    };
    // Look before writing: only an original that still reads as recorded is
    // folded; anything else may be the provider's own later work.
    let verified = (|| -> Result<()> {
        ensure!(
            held.database_at(&directory, &main.1)? && held.journal_at(&directory, &journal.1)?,
            "the database or its journal was replaced while it was being opened"
        );
        integrity(&connection)?;
        ensure!(
            content(&connection)? == manifest.content,
            "its content differs from the record taken before an earlier pass stopped"
        );
        #[cfg(test)]
        tests::probe(&path, "recover: before the checkpoint");
        ensure!(
            checkpoint(&connection)? == manifest.content,
            "its content after folding differs from the record taken before"
        );
        Ok(())
    })();
    let closed = close(connection);
    drop(held);
    match verified.and(closed) {
        Ok(()) => {
            retire_fold_folder(chat, chat_path, &label)?;
            Ok(1)
        }
        Err(error) => Err(stranded(
            format!(
            "the database now differs from what was recorded before ({error:#}). Nothing was put \
             back, because the difference may be the provider's own later work"
        ),
            Some(&directory),
        )),
    }
}

#[cfg(test)]
#[path = "journal_fold_tests.rs"]
mod tests;

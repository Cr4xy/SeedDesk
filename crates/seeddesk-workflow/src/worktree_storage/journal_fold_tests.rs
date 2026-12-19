use super::super::catalogs::{
    archived_provider_state_reclaimable, chat_directory, refuse_unfinished_journal_fold,
    slim_archived_provider_state, ProviderStateSlimming,
};
use super::super::storage_tests::{
    assert_err_contains, err_text, provider_state_root, put, with_mode, CHAT, OTHER,
};
use super::*;
use std::{cell::RefCell, collections::BTreeMap, os::unix::fs::symlink};

pub(super) const SIMULATED_STOP: &str = "simulated stop";

/// Where a test stops a pass as if its process had died, or changes the
/// database after folding as if folding had lost something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    AfterRecord,
    AfterFold,
    DuringRestore,
    ChangeAfterFold,
    /// Another writer changes the database after the copy, before the lock.
    WriteBeforeLock,
    UnexpectedEntry,
}

thread_local! {
    static ARMED: RefCell<Vec<Point>> = const { RefCell::new(Vec::new()) };
    static CHECKPOINTS: RefCell<usize> = const { RefCell::new(0) };
    static AFTER_WRITE: RefCell<Option<(Vec<u8>, Vec<u8>)>> = const { RefCell::new(None) };
}

pub(super) fn leave_unexpected_entry(folder: &Path) {
    if stop_at(Point::UnexpectedEntry) {
        fs::create_dir(folder.join("unexpected")).unwrap();
    }
}

thread_local! {
    /// While a test watches, every step the fold names: whether a second
    /// process was refused the database there.
    static PROBES: RefCell<Option<Vec<(&'static str, bool)>>> = const { RefCell::new(None) };
}

const PROBE_DATABASE: &str = "SEEDDESK_JOURNAL_FOLD_PROBE_DATABASE";
const PROBE_TEST: &str = "worktree_storage::journal_fold::tests::second_process_writer";

/// Run as its own process by `probe`: try to start writing the database, with
/// no busy wait, and pass only when SQLite refuses. Run by the test runner
/// itself, without the variable, it has nothing to probe.
#[test]
fn second_process_writer() {
    let Some(database) = std::env::var_os(PROBE_DATABASE) else {
        return;
    };
    let connection =
        Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    connection.busy_timeout(Duration::ZERO).unwrap();
    // Even when it may write, it writes nothing: it only rolls back, and
    // closing it must not fold the journal either.
    assert!(connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap());
    match connection.execute_batch("BEGIN IMMEDIATE") {
        Err(error)
            if matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            ) => {}
        other => panic!("a second process could start writing the database: {other:?}"),
    }
}

fn second_process_refused(database: &Path) -> bool {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", PROBE_TEST, "--test-threads=1"])
        .env(PROBE_DATABASE, database)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    // A run that selected no test would also succeed; only the helper's own
    // pass is a refusal.
    let refused = output.status.success() && report.contains("1 passed");
    assert!(
        refused || report.contains("1 failed"),
        "the second process did not run its probe: {report}"
    );
    refused
}

pub(super) fn probe(database: &Path, stage: &'static str) {
    if PROBES.with(|probes| probes.borrow().is_none()) {
        return;
    }
    let refused = second_process_refused(database);
    PROBES.with(|probes| probes.borrow_mut().as_mut().unwrap().push((stage, refused)));
}

fn start_probing() {
    PROBES.with(|probes| *probes.borrow_mut() = Some(Vec::new()));
}

fn stop_probing() -> Vec<(&'static str, bool)> {
    PROBES.with(|probes| probes.borrow_mut().take().unwrap())
}

thread_local! {
    /// While set, every lookup of a free kept name fails, as on a failing
    /// disk; counts them so a search that never ends fails instead of hanging.
    static FAILING_KEPT_LOOKUPS: RefCell<Option<usize>> = const { RefCell::new(None) };
}

pub(super) fn kept_lookup(status: Result<Option<libc::stat>>) -> Result<Option<libc::stat>> {
    FAILING_KEPT_LOOKUPS.with(|failing| match failing.borrow_mut().as_mut() {
        None => status,
        Some(count) => {
            *count += 1;
            assert!(*count <= 1000, "the search for a free name never ends");
            Err(anyhow!("simulated input/output error"))
        }
    })
}

pub(super) fn count_checkpoint() {
    CHECKPOINTS.with(|count| *count.borrow_mut() += 1);
}

fn checkpoints() -> usize {
    CHECKPOINTS.with(|count| *count.borrow())
}

/// A writer that did not hold the chat's claims: it adds a row and closes,
/// leaving its journal, and the files as it left them are kept for the test.
pub(super) fn write_before_lock(database: &Path) {
    if !stop_at(Point::WriteBeforeLock) {
        return;
    }
    write_rows(database, "written by another program", 1);
    AFTER_WRITE.with(|after| {
        *after.borrow_mut() = Some((
            fs::read(database).unwrap(),
            fs::read(path_with(database, "-wal")).unwrap(),
        ))
    });
}

fn open_no_ckpt(database: &Path) -> Connection {
    let connection = Connection::open(database).unwrap();
    assert!(connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap());
    connection
}

/// Copy `database` and any `-wal`/`-shm` sidecars to a fresh temporary directory
/// so readers never open or disturb the original files.
fn copy_db_bundle(database: &Path) -> (tempfile::TempDir, PathBuf) {
    let copy = tempfile::tempdir().unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let source = path_with(database, suffix);
        if source.exists() {
            fs::copy(&source, copy.path().join(format!("{COPY}{suffix}"))).unwrap();
        }
    }
    let copied = copy.path().join(COPY);
    (copy, copied)
}

fn write_rows(database: &Path, body: &str, count: usize) {
    let writer = open_no_ckpt(database);
    writer
        .execute_batch("PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    for _ in 0..count {
        writer
            .execute("INSERT INTO notes(body) VALUES (?1)", [body])
            .unwrap();
    }
}

fn rows_with(database: &Path, body: &str) -> i64 {
    let (_copy, copied) = copy_db_bundle(database);
    let reader = Connection::open_with_flags(copied, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    reader
        .query_row(
            "SELECT count(*) FROM notes WHERE body = ?1",
            [body],
            |row| row.get(0),
        )
        .unwrap()
}

fn arm(points: &[Point]) {
    ARMED.with(|armed| armed.borrow_mut().extend_from_slice(points));
}

pub(super) fn stop_at(point: Point) -> bool {
    ARMED.with(|armed| {
        let mut armed = armed.borrow_mut();
        match armed.iter().position(|armed| *armed == point) {
            Some(index) => {
                armed.remove(index);
                true
            }
            None => false,
        }
    })
}

pub(super) fn after_fold(connection: &Connection, after: Content) -> Result<Content> {
    if !stop_at(Point::ChangeAfterFold) {
        return Ok(after);
    }
    connection.execute("INSERT INTO notes(body) VALUES ('not in the record')", [])?;
    content(connection)
}

const CODEX: &str = "codex:gpt-6.1-sol-xhigh";

struct Fixture {
    _temporary: tempfile::TempDir,
    common: PathBuf,
    model: PathBuf,
}

impl Fixture {
    fn state(&self) -> PathBuf {
        self.model.join("state_5.sqlite")
    }

    fn wal(&self) -> PathBuf {
        path_with(&self.state(), "-wal")
    }

    fn chat_root(&self) -> PathBuf {
        self.model.parent().unwrap().to_path_buf()
    }

    fn fold_dir(&self) -> PathBuf {
        self.chat_root().join(FOLD_DIRECTORY)
    }

    fn failure_record(&self) -> PathBuf {
        self.chat_root().join(FAILURE_RECORD)
    }

    fn db_pair(&self) -> (Vec<u8>, Vec<u8>) {
        (
            fs::read(self.state()).unwrap(),
            fs::read(self.wal()).unwrap(),
        )
    }

    fn wal_len(&self) -> u64 {
        fs::metadata(self.wal()).unwrap().len()
    }

    fn slim(&self) -> Result<ProviderStateSlimming> {
        slim_archived_provider_state(&self.common, CHAT)
    }

    fn reclaimable(&self) -> Result<bool> {
        archived_provider_state_reclaimable(&self.common, CHAT)
    }

    fn refuse_unfinished(&self) -> Result<()> {
        refuse_unfinished_journal_fold(&self.common, CHAT)
    }

    #[track_caller]
    fn stop_restore(&self) {
        arm(&[Point::ChangeAfterFold, Point::DuringRestore]);
        assert_err_contains(self.slim(), &[SIMULATED_STOP]);
    }
}

/// A database as a stopped provider leaves it: older rows folded into the
/// file, newer ones only in its write-ahead journal, which nothing folded in.
fn provider_database(path: &Path, rows: i64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let connection = open_no_ckpt(path);
    connection
        .execute_batch(
            "PRAGMA page_size = 8192; PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             PRAGMA user_version = 7; PRAGMA application_id = 99;
             CREATE TABLE notes(id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT, weight REAL,
                                payload BLOB, missing);
             CREATE INDEX notes_body ON notes(body);
             CREATE TABLE edges(parent TEXT, child TEXT, PRIMARY KEY(parent, child)) WITHOUT ROWID;
             CREATE TABLE odd(rowid TEXT, value INTEGER);",
        )
        .unwrap();
    let insert = |from: i64, to: i64| {
        for row in from..to {
            connection
                .execute(
                    "INSERT INTO notes(body, weight, payload) VALUES (?1, ?2, ?3)",
                    rusqlite::params![format!("note {row}"), row as f64 * 0.5, vec![row as u8; 16]],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO edges VALUES (?1, ?2)",
                    rusqlite::params![format!("p{}", row % 7), format!("c{row}")],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO odd VALUES (?1, ?2)",
                    rusqlite::params![format!("r{row}"), row],
                )
                .unwrap();
        }
    };
    insert(0, rows / 2);
    connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    insert(rows / 2, rows);
    connection
        .execute("DELETE FROM notes WHERE id % 5 = 0", [])
        .unwrap();
    drop(connection);
    assert!(
        fs::metadata(path_with(path, "-wal")).unwrap().len() > 0,
        "the fixture leaves an unfolded journal"
    );
}

fn fixture() -> Fixture {
    let temporary = tempfile::tempdir().unwrap();
    let common = temporary.path().join("common.git");
    let model = provider_state_root(&common, CHAT).join(CODEX);
    provider_database(&model.join("state_5.sqlite"), 400);
    provider_database(&model.join("logs_2.sqlite"), 50);
    put(
        &model.join("sessions/2026/10/rollout.jsonl"),
        b"precious rollout",
    );
    put(&model.join("auth.json"), b"credential");
    provider_database(
        &provider_state_root(&common, OTHER)
            .join(CODEX)
            .join("state_5.sqlite"),
        20,
    );
    Fixture {
        _temporary: temporary,
        common,
        model,
    }
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                pending.push(path);
            } else {
                found.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    found
}

fn content_of(database: &Path) -> Content {
    let (_copy, copied) = copy_db_bundle(database);
    read_copy(&copied).unwrap()
}

fn header(database: &Path) -> [u8; 100] {
    fs::read(database).unwrap()[..100].try_into().unwrap()
}

fn path_with(database: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", database.display()))
}

#[test]
fn a_real_unfolded_journal_folds_with_identical_content_and_format() {
    let fixture = fixture();
    let state = fixture.state();
    let chat_root = fixture.chat_root();
    let other_root = chat_root.with_file_name(OTHER);
    let before = content_of(&state);
    assert_eq!(
        before.rows,
        400 - 80 + 400 + 400 + 1,
        "notes, edges, odd and the sequence"
    );
    let header_before = header(&state);
    let index_before = fs::read(path_with(&state, "-shm")).unwrap();
    let strip_folded = |mut map: BTreeMap<PathBuf, Vec<u8>>| {
        map.remove(Path::new(CODEX).join("state_5.sqlite").as_path());
        map.remove(Path::new(CODEX).join("state_5.sqlite-wal").as_path());
        map
    };
    let kept = strip_folded(files(&chat_root));
    let other_before = files(&other_root);
    let journal_before = fixture.wal_len();

    assert!(fixture.reclaimable().unwrap());
    assert_eq!(fixture.slim().unwrap().journals_folded, 1);

    assert_eq!(
        fixture.wal_len(),
        0,
        "the journal of {journal_before} bytes is folded in and emptied"
    );
    assert_eq!(
        content_of(&state),
        before,
        "every row and format field is the same"
    );
    let header_after = header(&state);
    for (field, range) in [
        ("page size", 16..18),
        ("journal mode", 18..20),
        ("encoding", 56..60),
        ("user_version", 60..64),
        ("application_id", 68..72),
        ("writer version", 96..100),
    ] {
        assert_eq!(header_after[range.clone()], header_before[range], "{field}");
    }
    assert_eq!(&header_after[16..18], &8192u16.to_be_bytes());
    assert_eq!(
        header_after[18..20],
        [2, 2],
        "still a write-ahead-journal database"
    );
    assert_eq!(
        fs::read(path_with(&state, "-shm")).unwrap(),
        index_before,
        "the index file is not written"
    );
    assert_eq!(
        strip_folded(files(&chat_root)),
        kept,
        "logs_2, the rollout, credentials: every other byte stays"
    );
    assert_eq!(
        files(&other_root),
        other_before,
        "another chat is untouched"
    );
    assert!(!fixture.fold_dir().exists());
    assert!(!fixture.failure_record().exists());
    assert!(!fixture.reclaimable().unwrap());

    let reader = Connection::open_with_flags(&state, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let notes: i64 = reader
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(notes, 320);
    let last: String = reader
        .query_row(
            "SELECT body FROM notes ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(last, "note 398");
}

#[test]
fn a_database_another_connection_holds_open_is_left_for_a_later_pass() {
    let fixture = fixture();
    let state = fixture.state();
    let holder = open_no_ckpt(&state);
    let before: i64 = holder
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .unwrap();
    let pair = fixture.db_pair();

    assert_err_contains(fixture.slim(), &["open in another program"]);
    assert_eq!(fixture.db_pair(), pair);
    assert!(!fixture.fold_dir().exists(), "the copy is gone");
    assert!(
        !fixture.failure_record().exists(),
        "a database in use is no failure"
    );
    let still: i64 = holder
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(still, before);
    drop(holder);

    assert_eq!(fixture.slim().unwrap().journals_folded, 1);
    assert_eq!(fixture.wal_len(), 0);
}

#[test]
fn a_difference_after_folding_puts_the_original_back_and_leaves_the_chat_alone() {
    let fixture = fixture();
    let state = fixture.state();
    let pair = fixture.db_pair();
    let before = content_of(&state);

    arm(&[Point::ChangeAfterFold]);
    assert_err_contains(fixture.slim(), &["put back exactly as they were"]);
    assert_eq!(
        fixture.db_pair(),
        pair,
        "the database and journal are their copy again"
    );
    assert_eq!(content_of(&state), before);
    assert!(fixture.failure_record().exists());
    assert!(!fixture.fold_dir().exists());

    put(&fixture.model.join("models_cache.json"), b"{}");
    assert_err_contains(fixture.reclaimable(), &["left alone from now on"]);
    assert!(fixture.slim().is_err());
    assert_eq!(fs::read(&state).unwrap(), pair.0);
    assert!(
        fixture.model.join("models_cache.json").exists(),
        "not even a cache is removed"
    );
}

#[test]
fn a_pass_stopped_after_folding_leaves_a_restorable_copy_and_the_next_pass_finishes() {
    let fixture = fixture();
    let state = fixture.state();
    let (database, journal) = fixture.db_pair();
    let before = content_of(&state);

    arm(&[Point::AfterFold]);
    assert_err_contains(fixture.slim(), &[SIMULATED_STOP]);
    let folder = fixture.fold_dir();
    assert_eq!(fixture.wal_len(), 0);
    // The original could be put back from the copy at this point.
    assert_eq!(fs::read(folder.join(COPY)).unwrap(), database);
    assert_eq!(
        fs::read(folder.join(format!("{COPY}-wal"))).unwrap(),
        journal
    );
    assert!(folder.join(MANIFEST).exists());
    assert!(fixture.reclaimable().unwrap());

    assert_eq!(fixture.slim().unwrap().journals_folded, 1);
    assert!(!folder.exists());
    assert_eq!(content_of(&state), before);
    assert!(!fixture.failure_record().exists());
}

#[test]
fn a_pass_stopped_before_folding_or_while_copying_finishes_on_the_next_pass() {
    let fixture = fixture();
    let state = fixture.state();
    let before = content_of(&state);
    arm(&[Point::AfterRecord]);
    assert!(fixture.slim().is_err());
    assert!(fixture.wal_len() > 0);
    assert_eq!(fixture.slim().unwrap().journals_folded, 1);
    assert_eq!(fixture.wal_len(), 0);
    assert_eq!(content_of(&state), before);

    // A copy without its record was stopped while copying: it is dropped and
    // the journal folded afresh.
    let fixture = self::fixture();
    let state = fixture.state();
    put(&fixture.fold_dir().join(COPY), b"half a copy");
    let before = content_of(&state);
    assert_eq!(fixture.slim().unwrap().journals_folded, 1);
    assert!(!fixture.fold_dir().exists());
    assert_eq!(content_of(&state), before);
}

#[test]
fn a_restore_stopped_partway_is_finished_by_the_next_pass() {
    let fixture = fixture();
    let pair = fixture.db_pair();

    fixture.stop_restore();
    assert!(fixture.fold_dir().join(MANIFEST).exists());
    assert!(!fixture.failure_record().exists());

    assert_err_contains(fixture.slim(), &["put back exactly as they were"]);
    assert_eq!(fixture.db_pair(), pair);
    assert!(fixture.failure_record().exists());
    assert!(!fixture.fold_dir().exists());
}

#[test]
fn a_database_changed_after_a_stopped_pass_keeps_both_and_is_reported() {
    let fixture = fixture();
    let state = fixture.state();
    let database = fs::read(&state).unwrap();
    arm(&[Point::AfterRecord]);
    assert!(fixture.slim().is_err());
    // The chat was restored and its provider wrote on before archiving again.
    let provider = open_no_ckpt(&state);
    provider
        .execute("INSERT INTO notes(body) VALUES ('later work')", [])
        .unwrap();
    drop(provider);
    let changed = fixture.db_pair();

    assert_err_contains(fixture.slim(), &["Nothing was put back"]);
    assert_eq!(
        fixture.db_pair(),
        changed,
        "the provider's later work is not touched"
    );
    assert_eq!(
        fs::read(fixture.fold_dir().join(COPY)).unwrap(),
        database,
        "the copy is kept"
    );
    assert!(fixture.failure_record().exists());
    assert!(fixture.reclaimable().is_err());
}

#[test]
fn a_pass_folds_a_bounded_amount_and_only_listed_plain_databases() {
    let fixture = fixture();
    let goals = fixture.model.join("goals_1.sqlite");
    provider_database(&goals, 30);
    let unknown = fixture.model.join("state_6.sqlite");
    provider_database(&unknown, 30);
    let historic = fixture
        .model
        .with_file_name("historic-model")
        .join("state_5.sqlite");
    provider_database(&historic, 30);
    let logs = fixture.model.join("logs_2.sqlite");
    let untouched = [&unknown, &historic, &logs].map(|database| {
        (
            fs::read(database).unwrap(),
            fs::read(path_with(database, "-wal")).unwrap(),
        )
    });
    let chat = chat_directory(&fixture.common, CHAT).unwrap().unwrap();
    let path = fixture.chat_root();
    assert_eq!(
        fold(&chat, &path, 1).unwrap(),
        1,
        "one database per small pass"
    );
    assert_eq!(fold(&chat, &path, 1).unwrap(), 1);
    assert_eq!(fold(&chat, &path, 1).unwrap(), 0);
    for database in [&goals, &fixture.state()] {
        assert_eq!(fs::metadata(path_with(database, "-wal")).unwrap().len(), 0);
    }
    for (database, (main, journal)) in [&unknown, &historic, &logs].iter().zip(untouched) {
        assert_eq!(fs::read(database).unwrap(), main, "{}", database.display());
        assert_eq!(fs::read(path_with(database, "-wal")).unwrap(), journal);
    }

    // A journal that is a link is not the provider's own and is never opened.
    let fixture = self::fixture();
    let state = fixture.state();
    let journal = fixture.wal();
    let elsewhere = fixture.model.join("elsewhere-wal");
    fs::rename(&journal, &elsewhere).unwrap();
    symlink(&elsewhere, &journal).unwrap();
    let database = fs::read(&state).unwrap();
    let chat = chat_directory(&fixture.common, CHAT).unwrap().unwrap();
    assert!(!present(&chat).unwrap());
    assert_eq!(fixture.slim().unwrap().journals_folded, 0);
    assert_eq!(fs::read(&state).unwrap(), database);
}

/// The chat writes its provider state, so an index that is a pipe is not the
/// provider's own: the database is left alone without the pass waiting on it,
/// and no later pass is due for it.
#[test]
fn an_index_that_is_no_regular_file_is_left_alone_without_waiting() {
    use std::os::unix::ffi::OsStrExt;
    let fixture = fixture();
    let state = fixture.state();
    let index = path_with(&state, "-shm");
    match fs::remove_file(&index) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove the fixture's index: {error}"),
    }
    let named = std::ffi::CString::new(index.as_os_str().as_bytes()).unwrap();
    // SAFETY: `named` is a valid NUL-terminated path for this call.
    assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), 0o600) }, 0);
    let database = fs::read(&state).unwrap();
    let journal = fs::read(fixture.wal()).unwrap();
    assert!(!journal.is_empty(), "the journal is still unfolded");
    let chat = chat_directory(&fixture.common, CHAT).unwrap().unwrap();
    assert!(!present(&chat).unwrap());
    assert_eq!(fixture.slim().unwrap().journals_folded, 0);
    assert_eq!(fs::read(&state).unwrap(), database);
    assert_eq!(fs::read(fixture.wal()).unwrap(), journal);
}

#[test]
fn a_restore_interrupted_and_then_written_to_keeps_the_new_rows_and_the_copy() {
    let fixture = fixture();
    let state = fixture.state();
    let database = fs::read(&state).unwrap();
    fixture.stop_restore();
    // The chat was restored, its provider wrote new turns, and it was
    // archived again before any pass finished the restore.
    write_rows(&state, "a turn after the restore", 5);
    let newer = fixture.db_pair();

    assert_err_contains(fixture.slim(), &["changed after the fold", "MiB"]);
    assert_eq!(rows_with(&state, "a turn after the restore"), 5);
    assert_eq!(
        fixture.db_pair(),
        newer,
        "the newer database and journal are untouched"
    );
    assert_eq!(
        fs::read(fixture.fold_dir().join(COPY)).unwrap(),
        database,
        "the copy is kept"
    );
    assert!(fixture.failure_record().exists());
    assert!(fixture.slim().is_err());
    assert_eq!(rows_with(&state, "a turn after the restore"), 5);
}

#[test]
fn a_write_between_the_copy_and_the_lock_is_never_folded_or_overwritten() {
    let fixture = fixture();
    let state = fixture.state();
    let before = checkpoints();
    arm(&[Point::WriteBeforeLock]);
    assert_err_contains(fixture.slim(), &["changed after its safety copy was taken"]);
    assert_eq!(checkpoints(), before, "nothing was folded");
    let after_write = AFTER_WRITE.with(|after| after.borrow_mut().take()).unwrap();
    assert_eq!(
        fixture.db_pair(),
        after_write,
        "the original is exactly as the other writer left it"
    );
    assert!(!fixture.fold_dir().exists(), "the copy is gone");
    assert!(
        !fixture.failure_record().exists(),
        "an intact database is left for a later pass, not parked"
    );
    assert_eq!(rows_with(&state, "written by another program"), 1);

    assert_eq!(fixture.slim().unwrap().journals_folded, 1);
    assert_eq!(fixture.wal_len(), 0);
    assert_eq!(rows_with(&state, "written by another program"), 1);
}

#[test]
fn a_failure_record_removed_by_hand_never_lets_an_old_copy_replace_newer_work() {
    let fixture = fixture();
    let state = fixture.state();
    let database = fs::read(&state).unwrap();
    arm(&[Point::ChangeAfterFold]);
    let failed = with_mode(&fixture.model, 0o500, 0o755, || fixture.slim());
    assert_err_contains(
        failed,
        &[
            "putting its copy back stopped with an error",
            "must not be removed",
        ],
    );
    let record = fixture.failure_record();
    assert!(record.exists());
    assert!(fixture.fold_dir().join(COPY).exists());

    // The person removes the record, the chat is used and archived again.
    fs::remove_file(&record).unwrap();
    write_rows(&state, "a turn after the record was removed", 3);
    let newer = fixture.db_pair();
    assert_err_contains(fixture.slim(), &["changed after the fold"]);
    assert_eq!(rows_with(&state, "a turn after the record was removed"), 3);
    assert_eq!(fixture.db_pair(), newer);
    assert_eq!(fs::read(fixture.fold_dir().join(COPY)).unwrap(), database);
    assert!(record.exists());
}

#[test]
fn a_second_process_is_refused_at_every_step_of_a_fold() {
    let fixture = fixture();
    let state = fixture.state();
    assert!(
        !second_process_refused(&state),
        "the probe can open the database when nothing holds it"
    );
    start_probing();
    let folded = fixture.slim().unwrap();
    let probes = stop_probing();
    assert_eq!(folded.journals_folded, 1);
    assert_eq!(
        probes.iter().map(|(stage, _)| *stage).collect::<Vec<_>>(),
        [
            "after hashing the database",
            "before the checkpoint",
            "after the checkpoint"
        ]
    );
    for (stage, refused) in probes {
        assert!(refused, "a second process could use the database {stage}");
    }
    assert!(!second_process_refused(&state), "the pass let go of it");

    // A pass that finishes an interrupted fold holds it the same way.
    let fixture = self::fixture();
    let state = fixture.state();
    arm(&[Point::AfterRecord]);
    assert!(fixture.slim().is_err());
    start_probing();
    assert_eq!(fixture.slim().unwrap().journals_folded, 1);
    let probes = stop_probing();
    assert_eq!(
        probes.iter().map(|(stage, _)| *stage).collect::<Vec<_>>(),
        ["recover: before the checkpoint"]
    );
    assert!(
        probes[0].1,
        "a second process could use the database while recovering"
    );
    assert!(!second_process_refused(&state));
}

#[test]
fn a_second_process_is_refused_before_every_rename_of_a_restore() {
    let fixture = fixture();
    let state = fixture.state();
    let database = fs::read(&state).unwrap();
    arm(&[Point::ChangeAfterFold]);
    start_probing();
    let failed = fixture.slim();
    let probes = stop_probing();
    assert_err_contains(failed, &["put back exactly as they were"]);
    assert_eq!(fs::read(&state).unwrap(), database);
    let stages = probes.iter().map(|(stage, _)| *stage).collect::<Vec<_>>();
    for stage in [
        "after hashing the database",
        "before the checkpoint",
        "after the checkpoint",
        "restore: after the hashes",
        "restore: before the index rename",
        "restore: before the journal rename",
        "restore: before the database rename",
    ] {
        assert!(
            stages.contains(&stage),
            "{stage} was not probed: {stages:?}"
        );
    }
    for (stage, refused) in probes {
        assert!(refused, "a second process could use the database {stage}");
    }
}

/// Extract the suggested folder name from a failure report keeping a pre-fold copy; renaming the
/// folder to that name is how the chat is restored while preserving the copy.
fn suggested_name(text: &str) -> PathBuf {
    let start = text.find("such as ").expect("a name is suggested") + "such as ".len();
    let end = start + text[start..].find(':').expect("the name ends");
    PathBuf::from(&text[start..end])
}

#[track_caller]
fn assert_tells_to_keep_the_copy(text: &str, folder: &Path) {
    for needed in [
        "may hold",
        "must not be removed",
        "MiB",
        &folder.display().to_string(),
        "rename",
    ] {
        assert!(text.contains(needed), "missing {needed:?}: {text}");
    }
    for misleading in [
        "remove that folder",
        "folder is gone",
        "no longer wanted",
        "once that folder",
    ] {
        assert!(!text.contains(misleading), "says {misleading:?}: {text}");
    }
}

#[test]
fn a_kept_copy_is_explained_and_the_chat_comes_back_once_the_person_renames_it() {
    let fixture = fixture();
    let state = fixture.state();
    let folder = fixture.fold_dir();
    fixture.stop_restore();
    write_rows(&state, "a turn after the restore", 2);
    let report = err_text(fixture.slim());
    assert_tells_to_keep_the_copy(&report, &folder);
    let refusal = err_text(fixture.refuse_unfinished());
    assert_tells_to_keep_the_copy(&refusal, &folder);

    let kept = suggested_name(&refusal);
    assert!(!kept.exists());
    fs::rename(&folder, &kept).unwrap();
    let copy = fs::read(kept.join(COPY)).unwrap();
    fixture.refuse_unfinished().unwrap();
    assert!(fixture.slim().is_err());
    fs::remove_file(fixture.failure_record()).unwrap();
    fixture.slim().unwrap();
    assert_eq!(
        fs::read(kept.join(COPY)).unwrap(),
        copy,
        "the kept copy is never touched"
    );
    assert_eq!(rows_with(&state, "a turn after the restore"), 2);
}

#[test]
fn a_fold_record_that_cannot_be_read_is_explained_and_never_strands_the_chat() {
    for manifest in [
        b"not a record".to_vec(),
        br#"{"schema":1}"#.to_vec(),
        serde_json::to_vec(&serde_json::json!({
            "schema": MANIFEST_SCHEMA, "stage": "copied", "model": "codex:gone",
            "database": "state_5.sqlite",
            "content": {"format": {"journal_mode": "wal", "page_size": 4096, "encoding": "UTF-8",
                "auto_vacuum": 0, "schema_version": 1, "user_version": 0, "application_id": 0},
                "rows": 0, "sha256": ""},
            "database_sha256": "", "journal_sha256": ""
        }))
        .unwrap(),
    ] {
        let fixture = fixture();
        let folder = fixture.fold_dir();
        put(&folder.join(MANIFEST), &manifest);
        put(&folder.join(COPY), b"a copy of some database");
        let report = err_text(fixture.slim());
        assert!(fixture.failure_record().exists(), "{report}");
        assert_tells_to_keep_the_copy(&report, &folder);
        let refusal = err_text(fixture.refuse_unfinished());
        assert_tells_to_keep_the_copy(&refusal, &folder);
        assert_eq!(
            fs::read(folder.join(COPY)).unwrap(),
            b"a copy of some database"
        );
        let kept = suggested_name(&refusal);
        assert!(!kept.exists());
        fs::rename(&folder, &kept).unwrap();
        fixture.refuse_unfinished().unwrap();
    }
}

#[test]
fn an_unexpected_entry_in_the_fold_folder_never_keeps_a_complete_chat_from_restoring() {
    let fixture = fixture();
    let state = fixture.state();
    let chat_root = fixture.chat_root();
    let before = content_of(&state);
    arm(&[Point::UnexpectedEntry]);
    let report = err_text(fixture.slim());
    assert_eq!(fixture.wal_len(), 0);
    assert_eq!(content_of(&state), before);
    fixture.refuse_unfinished().unwrap();
    assert!(!fixture.fold_dir().exists());
    let aside = fs::read_dir(&chat_root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".seeddesk-journal-fold-leftover")
        })
        .expect("the folder is moved aside");
    assert!(aside.join("unexpected").is_dir());
    assert!(report.contains(&aside.display().to_string()), "{report}");
}

#[test]
fn a_restore_stopped_after_its_journal_went_back_says_what_the_folder_still_holds() {
    let fixture = fixture();
    let state = fixture.state();
    let folder = fixture.fold_dir();
    fixture.stop_restore();
    // Stopped once the journal, too, was back in place: what the restore
    // does next, before the database.
    fs::rename(folder.join(format!("{COPY}-wal")), fixture.wal()).unwrap();
    write_rows(&state, "a turn after the journal went back", 1);
    let report = assert_err_contains(
        fixture.slim(),
        &[
            &format!("{COPY} ("),
            "already put back",
            "has changed since",
        ],
    );
    assert_tells_to_keep_the_copy(&report, &folder);
    assert!(
        !report.contains(&format!("{COPY}-wal beside it")),
        "the folder no longer holds that journal: {report}"
    );
    assert_eq!(rows_with(&state, "a turn after the journal went back"), 1);
}

#[test]
fn a_second_kept_copy_is_never_told_to_take_a_name_already_used() {
    let fixture = fixture();
    let state = fixture.state();
    let keep_both = |turn: &str| -> String {
        fixture.stop_restore();
        write_rows(&state, turn, 1);
        assert!(fixture.slim().is_err());
        err_text(fixture.refuse_unfinished())
    };
    let first = suggested_name(&keep_both("the first event"));
    assert!(!first.exists());
    fs::rename(fixture.fold_dir(), &first).unwrap();
    let kept = fs::read(first.join(COPY)).unwrap();
    fs::remove_file(fixture.failure_record()).unwrap();
    let second = suggested_name(&keep_both("the second event"));
    assert_ne!(second, first);
    assert!(!second.exists(), "{} already exists", second.display());
    assert_eq!(fs::read(first.join(COPY)).unwrap(), kept);
}

#[test]
fn a_fold_folder_that_can_be_neither_emptied_nor_moved_aside_is_explained() {
    let fixture = fixture();
    let chat_root = fixture.chat_root();
    let folder = fixture.fold_dir();
    for number in 1..=100 {
        fs::create_dir(chat_root.join(format!(".seeddesk-journal-fold-leftover-{number}")))
            .unwrap();
    }
    arm(&[Point::UnexpectedEntry]);
    let report = err_text(fixture.slim());
    assert_eq!(fixture.wal_len(), 0);
    assert!(
        folder.join("unexpected").is_dir(),
        "the folder is where it was"
    );
    assert!(!chat_root
        .join(".seeddesk-journal-fold-leftover-101")
        .exists());
    assert!(fixture.failure_record().exists(), "{report}");
    let refusal = err_text(fixture.refuse_unfinished());
    for text in [&report, &refusal] {
        for needed in [
            "could not be moved aside",
            "complete",
            &folder.display().to_string(),
        ] {
            assert!(text.contains(needed), "missing {needed:?}: {text}");
        }
    }
}

/// Static text audit of reaper crates (outside tests): ensures only `journal_fold` names provider
/// DBs/SQLite (beside scheduler stores), only `catalogs.rs` calls fold, and only reapers call the
/// pass after claiming the chat. Blind to dynamically built paths or `ProviderState` roots.
#[test]
fn provider_databases_are_named_only_by_the_fold_which_only_the_reapers_reach() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut sources = Vec::new();
    let mut pending = [
        "seeddesk-workflow",
        "seeddesk-mutator",
        "seeddesk-mutator-backend",
        "seeddesk-merge-manager",
    ]
    .map(|name| crates.join(name).join("src"))
    .to_vec();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "tests" {
                    pending.push(path);
                }
            } else if name.ends_with(".rs") && !name.ends_with("_tests.rs") && name != "tests.rs" {
                sources.push((
                    path.strip_prefix(crates).unwrap().display().to_string(),
                    outside_test_modules(&fs::read_to_string(&path).unwrap()),
                ));
            }
        }
    }
    sources.sort();
    // `sqlite_backup.rs` only snapshots a host Antigravity conversation
    // database with `VACUUM INTO` when forking a terminal session into a new
    // chat before that chat ever runs; it never names provider state.
    let opening = sources
        .iter()
        .filter(|(_, text)| text.contains("rusqlite") || text.contains("Connection::open"))
        .map(|(path, _)| path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        opening,
        [
            "seeddesk-workflow/src/sqlite_backup.rs",
            "seeddesk-workflow/src/worktree_storage/journal_fold.rs",
        ]
    );
    let naming = sources
        .iter()
        .filter(|(_, text)| names_a_database(text))
        .map(|(path, _)| path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        naming,
        ["seeddesk-workflow/src/worktree_storage/journal_fold.rs"],
        "a provider database file is named outside the fold"
    );
    // Audit justification for allowlisted `mutator-provider-state`/`private_provider_state` sites:
    // `catalogs.rs` (cleanup/fold), `provider_state.rs` (startup files, no DBs),
    // `codex_fork.rs`/`gemini_fork.rs` (pre-run fork staging), `codex/probe.rs` (disposable `/tmp`
    // probe), `workspace/storage.rs` (0700 dir setup).
    let provider_state = sources
        .iter()
        .filter(|(_, text)| {
            text.contains("mutator-provider-state") || text.contains("private_provider_state(")
        })
        .map(|(path, _)| path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        provider_state,
        [
            "seeddesk-mutator-backend/src/agents/codex_fork.rs",
            "seeddesk-mutator-backend/src/agents/gemini_fork.rs",
            "seeddesk-mutator-backend/src/agents/provider_state.rs",
            "seeddesk-mutator-backend/src/agents/providers/codex/probe.rs",
            "seeddesk-mutator-backend/src/workspace/storage.rs",
            "seeddesk-workflow/src/worktree_storage/catalogs.rs",
        ],
        "a new source reaches into provider state"
    );
    for (path, text) in &sources {
        if path.contains("scheduler_") || path == "seeddesk-workflow/src/sqlite_backup.rs" {
            assert!(
                !text.contains("mutator-provider-state") && !text.contains("provider_state"),
                "{path} may open provider state"
            );
        }
    }
    let folding = sources
        .iter()
        .filter(|(_, text)| text.contains("journal_fold::fold("))
        .map(|(path, _)| path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        folding,
        ["seeddesk-workflow/src/worktree_storage/catalogs.rs"]
    );
    let callers = sources
        .iter()
        .filter(|(path, text)| {
            !path.ends_with("catalogs.rs") && text.contains("slim_archived_provider_state(")
        })
        .collect::<Vec<_>>();
    assert_eq!(callers.len(), 2);
    for (path, text, function, claims) in [
        (
            "seeddesk-mutator-backend/src/workspace/cleanup.rs",
            &callers[1].1,
            "fn reclaim_archived_chat_observed(",
            ["claim_chat_quiescence(", "claim_workspace_lifecycle("],
        ),
        (
            "seeddesk-merge-manager/src/workspace_cleanup.rs",
            &callers[0].1,
            "fn clean_archived_mutator_chat(",
            [
                "CrossProcessLockPurpose::ChatProcessExclusion",
                "CrossProcessLockPurpose::MutatorWorkspaceCleanup",
            ],
        ),
    ] {
        assert!(callers.iter().any(|(caller, _)| caller == path), "{path}");
        let start = text
            .find(function)
            .unwrap_or_else(|| panic!("{path}: {function}"));
        let body = &text[start..];
        let call = body.find("slim_archived_provider_state(").unwrap();
        // The call is in this function, not in a later one.
        for next in ["\nfn ", "\npub(crate) fn ", "\npub(super) fn ", "\npub fn "] {
            assert!(
                !body[..call].contains(next),
                "{path}: the call is not in {function}"
            );
        }
        for claim in claims {
            let taken = body
                .find(claim)
                .unwrap_or_else(|| panic!("{path}: {claim}"));
            assert!(
                taken < call,
                "{path}: {claim} is taken after the fold is reached"
            );
        }
    }
}

fn names_a_database(text: &str) -> bool {
    DATABASES.iter().any(|(_, name)| text.contains(name))
}

/// Strip `#[cfg(test)]` inline modules (matching braces outside comments, strings, and chars) and
/// `mod tests;` declarations while keeping trailing code; fails on unclosed modules rather than
/// hiding code.
fn outside_test_modules(source: &str) -> String {
    let text = source.chars().collect::<Vec<_>>();
    let mut kept = String::new();
    let mut at = 0;
    while at < text.len() {
        if let Some(end) = test_module_end(&text, at) {
            at = end;
            continue;
        }
        let next = token_end(&text, at);
        kept.extend(&text[at..next]);
        at = next;
    }
    kept
}

/// Where the `#[cfg(test)]` module starting at `at` ends, if one starts
/// there. `at` is never inside a comment, string or character literal.
fn test_module_end(text: &[char], at: usize) -> Option<usize> {
    let starts = |at: usize, word: &str| {
        word.chars()
            .enumerate()
            .all(|(index, letter)| text.get(at + index) == Some(&letter))
    };
    let blank = |mut at: usize| loop {
        if text.get(at).is_some_and(|letter| letter.is_whitespace()) {
            at += 1;
        } else if starts(at, "//") || starts(at, "/*") {
            at = token_end(text, at);
        } else {
            break at;
        }
    };
    let cfg = "#[cfg(test)]";
    if !starts(at, cfg) {
        return None;
    }
    let mut at = blank(at + cfg.len());
    while starts(at, "#[") {
        at += 1;
        let mut depth = 0;
        loop {
            match text.get(at) {
                Some('[') => depth += 1,
                Some(']') => depth -= 1,
                None => panic!("an attribute never closes"),
                _ => {}
            }
            at = token_end(text, at);
            if depth == 0 {
                break;
            }
        }
        at = blank(at);
    }
    if starts(at, "pub") {
        at = blank(at + 3);
        if text.get(at) == Some(&'(') {
            at = text[at..].iter().position(|&letter| letter == ')')? + at + 1;
            at = blank(at);
        }
    }
    if !starts(at, "mod") || !text.get(at + 3)?.is_whitespace() {
        return None;
    }
    at = blank(at + 3);
    while text.get(at).is_some_and(|&letter| is_word(letter)) {
        at += 1;
    }
    at = blank(at);
    match text.get(at) {
        Some(';') => Some(at + 1),
        Some('{') => {
            let mut depth = 0;
            loop {
                match text.get(at) {
                    Some('{') => depth += 1,
                    Some('}') => depth -= 1,
                    None => panic!("a test module never closes"),
                    _ => {}
                }
                at = token_end(text, at);
                if depth == 0 {
                    break Some(at);
                }
            }
        }
        _ => None,
    }
}

fn is_word(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_'
}

fn token_end(text: &[char], at: usize) -> usize {
    let get = |at: usize| text.get(at).copied();
    let after = |from: usize, close: &[char]| {
        (from..text.len())
            .find(|&end| text[end..].starts_with(close))
            .map(|end| end + close.len())
            .unwrap_or_else(|| panic!("{close:?} never comes"))
    };
    match (text[at], get(at + 1), get(at + 2)) {
        ('/', Some('/'), _) => (at..text.len())
            .find(|&end| text[end] == '\n')
            .unwrap_or(text.len()),
        ('/', Some('*'), _) => {
            let mut depth = 0;
            let mut end = at;
            loop {
                if text[end..].starts_with(&['/', '*']) {
                    depth += 1;
                    end += 2;
                } else if text[end..].starts_with(&['*', '/']) {
                    depth -= 1;
                    end += 2;
                    if depth == 0 {
                        break end;
                    }
                } else if end < text.len() {
                    end += 1;
                } else {
                    panic!("a block comment never closes");
                }
            }
        }
        ('"', _, _) => {
            let mut end = at + 1;
            loop {
                match get(end) {
                    Some('\\') => end += 2,
                    Some('"') => break end + 1,
                    Some(_) => end += 1,
                    None => panic!("a string never closes"),
                }
            }
        }
        ('\'', Some('\\'), _) => after(at + 3, &['\''][..]),
        ('\'', Some(_), Some('\'')) => at + 3,
        (letter, _, _) if is_word(letter) => {
            // A raw string: r"…", r#"…"#, br"…" or cr"…".
            let mut start = at;
            if matches!(letter, 'b' | 'c') && get(at + 1) == Some('r') {
                start += 1;
            }
            if text[start] == 'r' {
                let hashes = text[start + 1..]
                    .iter()
                    .take_while(|&&letter| letter == '#')
                    .count();
                if get(start + 1 + hashes) == Some('"') {
                    let close = std::iter::once('"')
                        .chain(std::iter::repeat_n('#', hashes))
                        .collect::<Vec<_>>();
                    return after(start + 2 + hashes, close.as_slice());
                }
            }
            (at..text.len())
                .find(|&end| !is_word(text[end]))
                .unwrap_or(text.len())
        }
        _ => at + 1,
    }
}

#[test]
fn the_scanner_reads_production_code_after_an_inline_test_module() {
    let source = r##"const EARLY: &str = "early";
#[cfg(test)]
#[path = "elsewhere_tests.rs"]
mod elsewhere;
fn after_a_declaration() -> &'static str {
    "queue_1.sqlite"
}
#[cfg(test)]
mod tests {
    const BRACE: char = '}';
    const QUOTE: char = '"';
    const TEXT: &str = "}} not the end { \" }";
    const RAW: &str = r#"" } "#;
    // }
    /* } /* } */ } */
    fn inside<'a>(name: &'a str) -> &'a str {
        if name.is_empty() { "inside" } else { name }
    }
}
const NOTE: &str = "#[cfg(test)]\nmod hidden { } }";
fn later() -> &'static str {
    "state_5.sqlite"
}
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod helpers {
    fn more() {
        let _ = ('{', r"{", b'{', "helper");
    }
}
const LAST: &str = "last";
"##;
    let kept = outside_test_modules(source);
    for needed in [
        "\"early\"",
        "\"queue_1.sqlite\"",
        "mod hidden { } }",
        "\"state_5.sqlite\"",
        "\"last\"",
    ] {
        assert!(kept.contains(needed), "{needed} was cut: {kept}");
    }
    for cut in ["mod elsewhere", "not the end", "\"inside\"", "\"helper\""] {
        assert!(!kept.contains(cut), "{cut} was kept: {kept}");
    }
    let after_the_modules = &source[source.find("const NOTE").unwrap()..];
    assert!(names_a_database(&outside_test_modules(after_the_modules)));
    assert!(names_a_database(&kept));
}

#[test]
#[should_panic(expected = "never closes")]
fn the_scanner_refuses_a_test_module_that_never_closes() {
    outside_test_modules("#[cfg(test)]\nmod tests {\n    fn open() { \"}\" }\n");
}

#[test]
fn a_kept_copy_is_recorded_even_when_no_free_name_can_be_looked_up() {
    let fixture = fixture();
    fixture.stop_restore();
    write_rows(&fixture.state(), "a turn on a failing disk", 1);
    FAILING_KEPT_LOOKUPS.with(|failing| *failing.borrow_mut() = Some(0));
    let report = fixture.slim();
    FAILING_KEPT_LOOKUPS.with(|failing| *failing.borrow_mut() = None);
    let report = assert_err_contains(report, &["no name could be suggested"]);
    assert_tells_to_keep_the_copy(&report, &fixture.fold_dir());
    assert!(!report.contains("such as"), "{report}");
    let record = fs::read_to_string(fixture.failure_record()).unwrap();
    assert_eq!(record.trim(), report.trim());
}

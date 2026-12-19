//! Consistent single-file snapshot of an existing SQLite database (including
//! active WAL journals) without modifying or checkpointing the source.

use anyhow::{bail, ensure, Context, Result};
use rusqlite::{config::DbConfig, Connection, OpenFlags};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    time::Duration,
};

pub const MAX_SQLITE_BACKUP_BYTES: u64 = 512 * 1024 * 1024;

/// Copy `source` into a self-contained SQLite file at `destination` via
/// `VACUUM INTO`, folding any active WAL transactions into the snapshot
/// without writing to or checkpointing `source`.
pub fn backup_sqlite_database(source: &Path, destination: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(source)
        .with_context(|| format!("inspect SQLite database {}", source.display()))?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.nlink() == 1,
        "SQLite database {} must be an owned regular file",
        source.display()
    );
    ensure!(
        metadata.len() <= MAX_SQLITE_BACKUP_BYTES,
        "SQLite database {} exceeds the snapshot size bound",
        source.display()
    );
    let parent = destination
        .parent()
        .context("SQLite backup destination has no parent directory")?;
    let name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .context("SQLite backup destination has no UTF-8 file name")?;
    let temporary = parent.join(format!(
        ".{name}.sqlite-backup-{}",
        uuid::Uuid::new_v4().simple()
    ));

    // Open read-write without creating so SQLite can map an active WAL index
    // (`-shm`) if needed, while disabling checkpoint-on-close so closing this
    // connection never mutates the source database or its `-wal`. Fall back to
    // read-only if the source file itself is read-only. (`VACUUM INTO` only
    // takes a read transaction on `main` and writes exclusively to `temporary`;
    // `PRAGMA query_only = ON` would block writing `temporary`.)
    #[allow(clippy::disallowed_methods)]
    // host-open: reads the person's own terminal agy data, which no sandbox can write
    let connection = match Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(connection) => connection,
        Err(_) => Connection::open_with_flags(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open SQLite database {}", source.display()))?,
    };
    let _ = connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true);
    connection
        .busy_timeout(Duration::from_secs(5))
        .context("set SQLite backup busy timeout")?;

    let destination_text = temporary
        .to_str()
        .context("SQLite backup path is not valid UTF-8")?;
    let result = (|| -> Result<()> {
        connection
            .execute("VACUUM INTO ?1", [destination_text])
            .with_context(|| format!("snapshot SQLite database {}", source.display()))?;
        let copied = fs::symlink_metadata(&temporary)
            .with_context(|| format!("inspect SQLite snapshot {}", temporary.display()))?;
        ensure!(
            copied.is_file() && copied.len() <= MAX_SQLITE_BACKUP_BYTES,
            "SQLite snapshot {} exceeds the snapshot size bound",
            temporary.display()
        );
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("protect SQLite snapshot {}", temporary.display()))?;
        fs::rename(&temporary, destination)
            .with_context(|| format!("publish SQLite snapshot {}", destination.display()))?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        bail!("{error:#}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn backup_captures_uncheckpointed_wal_transactions_without_mutating_source() {
        let directory = tempdir().unwrap();
        let source = directory.path().join("conversation.db");
        let destination = directory.path().join("snapshot.db");

        let writer = Connection::open(&source).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE events (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
                 INSERT INTO events (body) VALUES ('before-checkpoint');",
            )
            .unwrap();
        // Keep the writer open with an uncheckpointed WAL transaction.
        writer
            .execute("INSERT INTO events (body) VALUES ('in-wal-only')", [])
            .unwrap();
        assert!(
            directory.path().join("conversation.db-wal").is_file(),
            "WAL file should hold uncommitted-to-main-db frames"
        );

        backup_sqlite_database(&source, &destination).unwrap();
        drop(writer);

        let reader =
            Connection::open_with_flags(&destination, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut statement = reader
            .prepare("SELECT body FROM events ORDER BY id ASC")
            .unwrap();
        let rows: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(rows, vec!["before-checkpoint", "in-wal-only"]);
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn backup_rejects_symlink_sources() {
        let directory = tempdir().unwrap();
        let real = directory.path().join("real.db");
        let link = directory.path().join("link.db");
        let destination = directory.path().join("snapshot.db");

        let connection = Connection::open(&real).unwrap();
        connection
            .execute("CREATE TABLE t (x INTEGER)", [])
            .unwrap();
        drop(connection);
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(backup_sqlite_database(&link, &destination).is_err());
        assert!(!destination.exists());
    }
}

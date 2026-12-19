//! A Mutator chat's archive state while a change to it waits for the chat's
//! workspace lifecycle claim.
//!
//! The `.archived` marker beside a chat's transcript is changed only under the
//! chat's workspace lifecycle claim, which is also what an archived chat's
//! workspace removal holds — in a Mutator window or in the merge-manager's
//! reaper — for as long as deleting its checkout takes. A person's Archive or
//! Restore must never be refused for that, so an archive change that finds the
//! claim held is left as a request instead: a small sidecar naming the state
//! the person asked for. The request *is* the chat's archive state from the
//! moment it is published; every reader answers it before the marker, and the
//! marker catches up under the claim:
//!
//! * whoever holds the claim settles every request before letting go — a
//!   removal also settles before deciding, so it never removes the checkout of
//!   a chat whose restore was asked for;
//! * a window's reconciliation settles a request it finds while the claim is
//!   free, so a crash anywhere in between strands nothing.
//!
//! Settling takes the request by renaming it to a second name before applying
//! it, so a newer press published meanwhile is never mistaken for the one
//! applied: it stays behind, and is settled next. Applying a request is
//! idempotent, which is what makes a crash between the rename and the removal
//! of the taken request harmless.
//!
//! Both names are coordination protocol between the Mutator and the merge
//! manager, exactly as the marker's own name is.

use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};

use seeddesk_core::lock_diagnostics::HeldFlock;

/// The newest archive change a person asked for that the chat's marker does
/// not show yet.
pub const MUTATOR_CHAT_ARCHIVE_REQUEST_SUFFIX: &str = ".archive-request";
/// An archive change a settlement has taken and is applying to the marker.
pub const MUTATOR_CHAT_ARCHIVE_REQUEST_TAKEN_SUFFIX: &str = ".archive-request.taken";
/// The durable intent to delete a wholly empty archived chat. A deletion
/// keeps the chat archived: a restore that reaches one is dropped.
pub const MUTATOR_CHAT_DELETING_SUFFIX: &str = ".deleting";
/// Lockless last-write-wins marker preserving a chat's worktrees (SeedDesk and asset repos) from
/// Mutator cleanup and merge-manager reaping when archived. Clearing it re-enables cleanup;
/// empty-chat deletion ignores it.
pub const MUTATOR_CHAT_KEEP_WORKTREE_SUFFIX: &str = ".keep-worktree";
/// How many requests one settlement applies. Every press replaces the one
/// request, so more than one is only ever a press arriving mid-settlement;
/// a request left over is the next settlement's.
pub const MAX_ARCHIVE_REQUESTS_PER_SETTLEMENT: usize = 4;

const ARCHIVE_REQUEST: &[u8] = b"archive\n";
const RESTORE_REQUEST: &[u8] = b"restore\n";
const MAX_ARCHIVE_REQUEST_BYTES: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveRequest {
    Archive,
    Restore,
}

impl ArchiveRequest {
    #[must_use]
    pub fn of(archived: bool) -> Self {
        if archived {
            Self::Archive
        } else {
            Self::Restore
        }
    }

    #[must_use]
    pub fn archived(self) -> bool {
        self == Self::Archive
    }

    #[must_use]
    pub fn contents(self) -> &'static [u8] {
        match self {
            Self::Archive => ARCHIVE_REQUEST,
            Self::Restore => RESTORE_REQUEST,
        }
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        match bytes {
            ARCHIVE_REQUEST => Some(Self::Archive),
            RESTORE_REQUEST => Some(Self::Restore),
            _ => None,
        }
    }
}

#[must_use]
pub fn archive_request_path(chat_store: &Path, identity: &str) -> PathBuf {
    chat_store.join(format!("{identity}{MUTATOR_CHAT_ARCHIVE_REQUEST_SUFFIX}"))
}

#[must_use]
pub fn taken_archive_request_path(chat_store: &Path, identity: &str) -> PathBuf {
    chat_store.join(format!(
        "{identity}{MUTATOR_CHAT_ARCHIVE_REQUEST_TAKEN_SUFFIX}"
    ))
}

#[must_use]
pub fn keep_worktree_path(chat_store: &Path, identity: &str) -> PathBuf {
    chat_store.join(format!("{identity}{MUTATOR_CHAT_KEEP_WORKTREE_SUFFIX}"))
}

/// Checks `.keep-worktree` under the workspace lifecycle claim: only an owned regular file counts
/// (symlinks/foreign files are ignored), while inspect errors propagate so uncertain removals abort
/// safely.
pub fn chat_keeps_worktree(chat_store: &Path, identity: &str) -> Result<bool> {
    let path = keep_worktree_path(chat_store, identity);
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Ok(false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open Mutator keep-worktree marker {}", path.display()))
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Mutator keep-worktree marker {}", path.display()))?;
    Ok(metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() })
}

/// The sidecar beside a workspace chat's transcript that records which
/// worktrees the chat opened (the Mutator's `store/worktrees.rs` owns it).
pub const MUTATOR_CHAT_WORKTREES_SUFFIX: &str = ".worktrees";
/// More than the record can honestly hold: a handful of commits and names.
const MAX_MUTATOR_CHAT_WORKTREES_BYTES: u64 = 16 * 1024;

#[derive(serde::Deserialize)]
struct RecordedWorktrees {
    worktrees: Vec<RecordedWorktree>,
}

#[derive(serde::Deserialize)]
struct RecordedWorktree {
    repository: String,
    opened: bool,
}

/// Returns recorded open worktree folder names (`SeedDesk` or asset repos) so archive cleanup
/// removes only those and preserves other folders; missing records return empty, unreadable ones
/// error so cleanup aborts safely.
pub fn recorded_open_worktrees(chat_store: &Path, identity: &str) -> Result<Vec<String>> {
    let path = chat_store.join(format!("{identity}{MUTATOR_CHAT_WORKTREES_SUFFIX}"));
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open Mutator chat worktree record {}", path.display()))
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Mutator chat worktree record {}", path.display()))?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.len() > MAX_MUTATOR_CHAT_WORKTREES_BYTES
    {
        bail!(
            "Mutator chat worktree record {} is not a bounded owned regular file",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    file.take(MAX_MUTATOR_CHAT_WORKTREES_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read Mutator chat worktree record {}", path.display()))?;
    let recorded: RecordedWorktrees = serde_json::from_slice(&bytes)
        .with_context(|| format!("decode Mutator chat worktree record {}", path.display()))?;
    Ok(recorded
        .worktrees
        .into_iter()
        .filter(|worktree| {
            let name = worktree.repository.as_str();
            worktree.opened
                && !name.is_empty()
                && name.len() <= 256
                && !name.contains('/')
                && name != "."
                && name != ".."
                && !name.chars().any(char::is_control)
        })
        .map(|worktree| worktree.repository)
        .collect())
}

/// Read one request file. Anything but an owned regular file holding exactly
/// one request reads as no request, so a bad sidecar leaves the marker in
/// charge rather than hiding or showing a chat by accident.
#[must_use]
pub fn read_archive_request(path: &Path) -> Option<ArchiveRequest> {
    #[allow(clippy::disallowed_methods)]
    // host-open: opens with O_NONBLOCK and checks the descriptor, so it never waits
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_ARCHIVE_REQUEST_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    ArchiveRequest::parse(&bytes)
}

/// The archive change this chat's marker still owes, if any: the newest
/// press, or else the one a settlement took and has not finished applying.
/// When this answers, it is the chat's archive state; otherwise the marker is.
#[must_use]
pub fn pending_archive_request(chat_store: &Path, identity: &str) -> Option<ArchiveRequest> {
    read_archive_request(&archive_request_path(chat_store, identity))
        .or_else(|| read_archive_request(&taken_archive_request_path(chat_store, identity)))
}

/// Whether either request name is present at all, which is what a
/// reconciliation asks before it reaches for the claim.
#[must_use]
pub fn archive_request_present(chat_store: &Path, identity: &str) -> bool {
    [
        archive_request_path(chat_store, identity),
        taken_archive_request_path(chat_store, identity),
    ]
    .iter()
    .any(|path| {
        !matches!(
            fs::symlink_metadata(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        )
    })
}

/// Caller must hold workspace lifecycle lock; apply must be idempotent for crash recovery.
pub fn settle_archive_requests(
    chat_store: &Path,
    identity: &str,
    lifecycle: &HeldFlock,
    mut apply: impl FnMut(ArchiveRequest) -> Result<()>,
    mut fence: impl FnMut(&str) -> Result<()>,
) -> Result<Option<ArchiveRequest>> {
    // The claim is the authority; holding it is the caller's part.
    let _ = lifecycle;
    let request = archive_request_path(chat_store, identity);
    let taken = taken_archive_request_path(chat_store, identity);
    let mut applied = None;
    for _ in 0..MAX_ARCHIVE_REQUESTS_PER_SETTLEMENT {
        // A taken request is older than any request beside it, so it is
        // applied first: one a crash left behind, or the one just taken.
        match fs::symlink_metadata(&taken) {
            Ok(metadata) => {
                if metadata.is_dir() {
                    bail!(
                        "chat {identity}'s taken archive request {} is a directory",
                        taken.display()
                    );
                }
                if let Some(change) = read_archive_request(&taken) {
                    apply(change)?;
                    applied = Some(change);
                }
                match fs::remove_file(&taken) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("remove settled archive request {}", taken.display())
                        })
                    }
                }
                fence("remove a settled archive request")?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect taken archive request {}", taken.display()))
            }
        }
        match fs::rename(&request, &taken) {
            Ok(()) => fence("take an archive request")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(applied),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("take archive request {}", request.display()))
            }
        }
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::lock_diagnostics::{CrossProcessLockPurpose, LockMode};

    const IDENTITY: &str = "0000000000000000000000000000a1c0";

    /// Only the worktrees a chat recorded as opened count, by a name that
    /// stays inside its directory; no record is none, and a damaged one is an
    /// error rather than an empty answer.
    #[test]
    fn recorded_open_worktrees_are_the_opened_ones_by_a_safe_name() {
        let store = tempfile::tempdir().unwrap();
        assert!(recorded_open_worktrees(store.path(), IDENTITY)
            .unwrap()
            .is_empty());
        let path = store
            .path()
            .join(format!("{IDENTITY}{MUTATOR_CHAT_WORKTREES_SUFFIX}"));
        let record = |repository: &str, opened: bool| {
            serde_json::json!({
                "repository": repository,
                "start_oid": "a".repeat(40),
                "base_branch": "main",
                "base_oid": "a".repeat(40),
                "opened": opened,
            })
        };
        seeddesk_atomic_file::write(
            &path,
            serde_json::json!({
                "schema": 1,
                "worktrees": [
                    record("SeedDesk", true),
                    record("apps", true),
                    record("prepared", false),
                    record("..", true),
                    record("a/b", true),
                ],
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            recorded_open_worktrees(store.path(), IDENTITY).unwrap(),
            ["SeedDesk", "apps"]
        );
        seeddesk_atomic_file::write(&path, "not json").unwrap();
        assert!(recorded_open_worktrees(store.path(), IDENTITY).is_err());
    }

    fn held_claim(directory: &Path) -> HeldFlock {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC)
            .open(directory.join(format!("{IDENTITY}.workspace.lock")))
            .unwrap();
        HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::WorkspaceRemoval,
        )
        .unwrap()
        .expect("the test's own claim is free")
    }

    #[test]
    fn the_newest_press_is_the_state_and_a_taken_one_stands_in_until_applied() {
        let store = tempfile::tempdir().unwrap();
        let store = store.path();
        assert_eq!(pending_archive_request(store, IDENTITY), None);
        assert!(!archive_request_present(store, IDENTITY));

        seeddesk_atomic_file::write(
            taken_archive_request_path(store, IDENTITY),
            ArchiveRequest::Archive.contents(),
        )
        .unwrap();
        assert_eq!(
            pending_archive_request(store, IDENTITY),
            Some(ArchiveRequest::Archive)
        );
        seeddesk_atomic_file::write(
            archive_request_path(store, IDENTITY),
            ArchiveRequest::Restore.contents(),
        )
        .unwrap();
        assert_eq!(
            pending_archive_request(store, IDENTITY),
            Some(ArchiveRequest::Restore),
            "a press beside a taken request is newer than it"
        );

        // Neither a foreign file nor stray content can stand for a press.
        seeddesk_atomic_file::write(archive_request_path(store, IDENTITY), b"restore").unwrap();
        fs::remove_file(taken_archive_request_path(store, IDENTITY)).unwrap();
        std::os::unix::fs::symlink("/dev/null", taken_archive_request_path(store, IDENTITY))
            .unwrap();
        assert_eq!(pending_archive_request(store, IDENTITY), None);
        assert!(archive_request_present(store, IDENTITY));
    }

    #[test]
    fn a_settlement_applies_the_taken_request_before_the_newer_one() {
        let store = tempfile::tempdir().unwrap();
        let store = store.path();
        let claim = held_claim(store);
        seeddesk_atomic_file::write(
            taken_archive_request_path(store, IDENTITY),
            ArchiveRequest::Archive.contents(),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            archive_request_path(store, IDENTITY),
            ArchiveRequest::Restore.contents(),
        )
        .unwrap();
        let mut applied = Vec::new();
        let mut fences = 0;
        let last = settle_archive_requests(
            store,
            IDENTITY,
            &claim,
            |change| {
                applied.push(change);
                Ok(())
            },
            |_| {
                fences += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(applied, [ArchiveRequest::Archive, ArchiveRequest::Restore]);
        assert_eq!(last, Some(ArchiveRequest::Restore));
        assert!(fences >= 3, "every rename and removal is fenced");
        assert!(!archive_request_present(store, IDENTITY));

        // A press published while the change it replaces is being applied
        // stays behind for the next settlement instead of being lost.
        seeddesk_atomic_file::write(
            archive_request_path(store, IDENTITY),
            ArchiveRequest::Archive.contents(),
        )
        .unwrap();
        let mut applied = Vec::new();
        settle_archive_requests(
            store,
            IDENTITY,
            &claim,
            |change| {
                applied.push(change);
                if applied.len() == 1 {
                    seeddesk_atomic_file::write(
                        archive_request_path(store, IDENTITY),
                        ArchiveRequest::Restore.contents(),
                    )
                    .unwrap();
                }
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(applied, [ArchiveRequest::Archive, ArchiveRequest::Restore]);
        assert!(!archive_request_present(store, IDENTITY));
    }

    #[test]
    fn a_failed_application_keeps_the_request_for_the_next_settlement() {
        let store = tempfile::tempdir().unwrap();
        let store = store.path();
        let claim = held_claim(store);
        seeddesk_atomic_file::write(
            archive_request_path(store, IDENTITY),
            ArchiveRequest::Restore.contents(),
        )
        .unwrap();
        assert!(settle_archive_requests(
            store,
            IDENTITY,
            &claim,
            |_| bail!("the marker could not be changed"),
            |_| Ok(()),
        )
        .is_err());
        assert_eq!(
            pending_archive_request(store, IDENTITY),
            Some(ArchiveRequest::Restore),
            "a request is the chat's state until it has been applied"
        );
        let mut applied = None;
        settle_archive_requests(
            store,
            IDENTITY,
            &claim,
            |change| {
                applied = Some(change);
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(applied, Some(ArchiveRequest::Restore));
        assert!(!archive_request_present(store, IDENTITY));
    }

    #[test]
    fn only_an_owned_regular_marker_keeps_the_worktree() {
        let store = tempfile::tempdir().unwrap();
        let store = store.path();
        assert!(!chat_keeps_worktree(store, IDENTITY).unwrap());

        seeddesk_atomic_file::write(keep_worktree_path(store, IDENTITY), b"").unwrap();
        assert!(chat_keeps_worktree(store, IDENTITY).unwrap());

        fs::remove_file(keep_worktree_path(store, IDENTITY)).unwrap();
        seeddesk_atomic_file::write(store.join("elsewhere"), b"").unwrap();
        std::os::unix::fs::symlink("elsewhere", keep_worktree_path(store, IDENTITY)).unwrap();
        assert!(
            !chat_keeps_worktree(store, IDENTITY).unwrap(),
            "a link is no choice, whatever it points at"
        );

        fs::remove_file(keep_worktree_path(store, IDENTITY)).unwrap();
        fs::create_dir(keep_worktree_path(store, IDENTITY)).unwrap();
        assert!(!chat_keeps_worktree(store, IDENTITY).unwrap());
    }
}

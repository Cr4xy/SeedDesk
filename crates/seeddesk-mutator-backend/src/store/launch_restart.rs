//! The records a terminal launch and a Mutator window exchange so that the
//! chats working when `sudo make run` replaces the session are continued in
//! the next one, as they are after **Restart SeedDesk**.
//!
//! All three live in the change-notice directory beside the chat store and
//! are claimed the way a selection request is, so exactly one window answers a
//! launch and exactly one takes its notices back. None of them carries state
//! of its own: the restart notices a window writes are the authority, and a
//! record nobody claims is reaped by the notice retention.
//!
//! Every window that answers launches also holds a shared lock on one presence
//! file for as long as it runs, and the kernel lets go of it however the window ends. A
//! launch that finds that lock free knows no window is open to answer it and
//! goes on at once instead of waiting for an answer nobody will give.

use super::*;
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    clear_lock_provenance_at, publish_lock_holder_at, CrossProcessLockPurpose, HeldFlock,
    LockAttempt, LockHolderSetEntry, LockMode,
};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The one request a launch leaves for whichever window reads the store
/// first. It holds the launch's request identity.
pub const LAUNCH_RESTART_REQUEST_NAME: &str = "launch-restart-request";
/// A window's answer to one request, holding how many notices it wrote.
const LAUNCH_RESTART_ANSWER_PREFIX: &str = "launch-restart-answer-";
/// A launch saying that it came back without restarting anything.
const LAUNCH_RESTART_WITHDRAWAL_PREFIX: &str = "launch-restart-withdrawal-";

/// The file every running Mutator window holds a shared lock on, beside the
/// chat store's other shared state.
const MUTATOR_WINDOW_PRESENCE_NAME: &str = "mutator-window-presence.lock";

pub struct MutatorWindowPresence {
    // Its record goes before the lock it describes.
    _holder: Option<LockHolderSetEntry>,
    _lock: HeldFlock,
}

/// A launch's request identity: 32 lowercase hexadecimal digits, the shape a
/// chat identity has, so each record's name stays short and bounded.
pub fn validate_launch_restart_request(request: &str) -> Result<()> {
    ensure!(
        is_chat_identity(request),
        "a launch's restart request is named by 32 lowercase hexadecimal digits"
    );
    Ok(())
}

impl ChatStore {
    /// Hold this window's share of the presence lock, so a launch asks it to
    /// continue its working chats. Only a launch's momentary probe ever holds
    /// the lock exclusively, so this waits for nothing longer than that.
    pub fn hold_mutator_window_presence(&self) -> Result<MutatorWindowPresence> {
        let path = self.mutator_window_presence_path();
        let mut file = open_mutator_window_presence(&path)?;
        let purpose = CrossProcessLockPurpose::MutatorWindowPresence;
        let lock = loop {
            match HeldFlock::acquire(file, LockMode::Shared, false, purpose)
                .context("hold the Mutator window presence lock")?
            {
                Ok(lock) => break lock,
                Err((returned, _interrupted)) => file = returned,
            }
        };
        // The kernel lock is the presence; the record only describes it, so
        // one that cannot be written takes nothing away.
        let holder = publish_lock_holder_at(&path, purpose, LockMode::Shared)
            .inspect_err(|error| {
                let _ = crate::diagnostic_line(format!(
                    "mutator_window_presence_unrecorded reason={}\n",
                    serde_json::to_string(&error.to_string()).unwrap_or_default()
                ));
            })
            .ok();
        Ok(MutatorWindowPresence {
            _holder: holder,
            _lock: lock,
        })
    }

    /// Whether any Mutator window is running, read without waiting: a window
    /// holds the presence lock, so it cannot be taken exclusively.
    pub fn mutator_window_is_running(&self) -> Result<bool> {
        let path = self.mutator_window_presence_path();
        let mut file = open_mutator_window_presence(&path)?;
        loop {
            match HeldFlock::acquire(
                file,
                LockMode::Exclusive,
                true,
                CrossProcessLockPurpose::MutatorWindowPresenceProbe,
            )
            .context("probe the Mutator window presence lock")?
            {
                Ok(probe) => {
                    // No window runs, so every record left was a crashed one's.
                    let _ = clear_lock_provenance_at(&path);
                    probe
                        .release()
                        .context("release the Mutator window presence probe")?;
                    return Ok(false);
                }
                Err((returned, LockAttempt::Interrupted)) => file = returned,
                Err((_, _held)) => return Ok(true),
            }
        }
    }

    fn mutator_window_presence_path(&self) -> PathBuf {
        self.shared_state_directory
            .join(MUTATOR_WINDOW_PRESENCE_NAME)
    }

    /// Ask whichever window reads the store next to write a restart notice
    /// beside every chat it sees working.
    pub fn request_launch_restart(&self, request: &str) -> Result<()> {
        validate_launch_restart_request(request)?;
        self.publish_change_notice_request(LAUNCH_RESTART_REQUEST_NAME, request)
    }

    /// Claim the request a launch left, so exactly one window answers it, and
    /// answer with its identity. With `only`, claim it only if it is that
    /// request: a launch taking back a request no window has claimed yet.
    pub fn take_launch_restart_request(&self, only: Option<&str>) -> Option<String> {
        self.take_change_notice_request(LAUNCH_RESTART_REQUEST_NAME, |request| {
            is_chat_identity(request) && only.is_none_or(|only| only == request)
        })
    }

    /// Tell the launch that made `request` how many notices this window wrote
    /// for it. It is written once they are all on disk, so a launch that reads
    /// it may replace the session.
    pub fn answer_launch_restart(&self, request: &str, armed: usize) -> Result<()> {
        validate_launch_restart_request(request)?;
        self.publish_change_notice_request(
            &format!("{LAUNCH_RESTART_ANSWER_PREFIX}{request}"),
            &armed.to_string(),
        )
    }

    pub fn take_launch_restart_answer(&self, request: &str) -> Option<usize> {
        validate_launch_restart_request(request).ok()?;
        self.take_change_notice_request(
            &format!("{LAUNCH_RESTART_ANSWER_PREFIX}{request}"),
            |_| true,
        )?
        .parse()
        .ok()
    }

    /// Say that the launch which made `request` came back without restarting
    /// anything, for the window that answered it to take its notices back.
    pub fn withdraw_launch_restart(&self, request: &str) -> Result<()> {
        validate_launch_restart_request(request)?;
        self.publish_change_notice_request(
            &format!("{LAUNCH_RESTART_WITHDRAWAL_PREFIX}{request}"),
            request,
        )
    }

    /// Claim the withdrawal of `request`, which only the window holding that
    /// request looks for: whether there was one.
    pub fn take_launch_restart_withdrawal(&self, request: &str) -> bool {
        validate_launch_restart_request(request).is_ok()
            && self
                .take_change_notice_request(
                    &format!("{LAUNCH_RESTART_WITHDRAWAL_PREFIX}{request}"),
                    |withdrawn| withdrawn == request,
                )
                .is_some()
    }

    pub fn launch_restart_withdrawal_is_pending(&self, request: &str) -> bool {
        validate_launch_restart_request(request).is_ok()
            && self.chat_change_notice_directory().is_ok_and(|directory| {
                directory
                    .join(format!("{LAUNCH_RESTART_WITHDRAWAL_PREFIX}{request}"))
                    .exists()
            })
    }
}

fn open_mutator_window_presence(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open the Mutator window presence lock {}", path.display()))?;
    let metadata = file.metadata().with_context(|| {
        format!(
            "inspect the Mutator window presence lock {}",
            path.display()
        )
    })?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.permissions().mode() & 0o077 == 0,
        "the Mutator window presence lock has unsafe identity, ownership, or permissions"
    );
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    const REQUEST: &str = "0000000000000000000000000000a001";
    const OTHER: &str = "0000000000000000000000000000a002";

    #[test]
    fn a_launch_sees_a_window_running_exactly_while_one_holds_its_presence() {
        let (_temporary, store) = test_chat_store();
        let launch = independently_reopened_chat_store(&store);
        assert!(!launch.mutator_window_is_running().unwrap());

        let first = store.hold_mutator_window_presence().unwrap();
        let second = independently_reopened_chat_store(&store)
            .hold_mutator_window_presence()
            .unwrap();
        assert!(launch.mutator_window_is_running().unwrap());
        drop(first);
        assert!(
            launch.mutator_window_is_running().unwrap(),
            "one window closing hid another that still runs"
        );
        drop(second);
        assert!(!launch.mutator_window_is_running().unwrap());

        // Probing takes nothing a window opening afterwards would wait for.
        let _reopened = store.hold_mutator_window_presence().unwrap();
        assert!(launch.mutator_window_is_running().unwrap());
    }

    #[test]
    fn exactly_one_window_claims_a_launchs_request() {
        let (_temporary, store) = test_chat_store();
        let first = independently_reopened_chat_store(&store);
        let second = independently_reopened_chat_store(&store);
        store.request_launch_restart(REQUEST).unwrap();

        assert_eq!(
            first.take_launch_restart_request(None),
            Some(REQUEST.to_owned())
        );
        assert_eq!(
            second.take_launch_restart_request(None),
            None,
            "a second window answered a request another had claimed"
        );
    }

    #[test]
    fn a_launch_takes_back_only_its_own_unclaimed_request() {
        let (_temporary, store) = test_chat_store();
        let window = independently_reopened_chat_store(&store);
        store.request_launch_restart(REQUEST).unwrap();

        assert_eq!(store.take_launch_restart_request(Some(OTHER)), None);
        assert_eq!(
            store.take_launch_restart_request(Some(REQUEST)),
            Some(REQUEST.to_owned())
        );
        assert_eq!(
            window.take_launch_restart_request(None),
            None,
            "a request its launch took back was still answered"
        );
    }

    #[test]
    fn an_answer_is_read_once_by_the_launch_it_answers() {
        let (_temporary, store) = test_chat_store();
        let window = independently_reopened_chat_store(&store);
        window.answer_launch_restart(REQUEST, 3).unwrap();

        assert_eq!(store.take_launch_restart_answer(OTHER), None);
        assert_eq!(store.take_launch_restart_answer(REQUEST), Some(3));
        assert_eq!(store.take_launch_restart_answer(REQUEST), None);
    }

    #[test]
    fn a_withdrawal_is_taken_once_by_the_window_holding_its_request() {
        let (_temporary, store) = test_chat_store();
        let window = independently_reopened_chat_store(&store);
        store.withdraw_launch_restart(REQUEST).unwrap();
        assert!(store.launch_restart_withdrawal_is_pending(REQUEST));

        assert!(
            !window.take_launch_restart_withdrawal(OTHER),
            "a window took the withdrawal of a request it never answered"
        );
        assert!(window.take_launch_restart_withdrawal(REQUEST));
        assert!(!store.launch_restart_withdrawal_is_pending(REQUEST));
        assert!(!window.take_launch_restart_withdrawal(REQUEST));
    }

    #[test]
    fn a_record_that_is_not_a_request_identity_is_never_written_or_answered() {
        let (_temporary, store) = test_chat_store();
        assert!(store.request_launch_restart("not-a-request").is_err());
        assert!(store
            .withdraw_launch_restart("../selection-request")
            .is_err());

        // Something else wrote the request's name: no window acts on it.
        store
            .publish_change_notice_request(LAUNCH_RESTART_REQUEST_NAME, "../../elsewhere")
            .unwrap();
        assert_eq!(store.take_launch_restart_request(None), None);
    }
}

use super::*;
use crate::{now_unix_ms, AgentModel};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The sidecar beside a chat's transcript saying that its agent was working
/// when the person confirmed **Restart SeedDesk**.
pub const CHAT_RESTART_NOTICE_SUFFIX: &str = ".restart-notice-v1";
/// More than any session identity a desktop launch writes, and short enough
/// that a foreign file cannot fill a record read back as agent input.
const MAX_RESTART_SESSION_BYTES: usize = 128;

/// Notice owed to a chat whose active turn was ended by **Restart SeedDesk**.
/// Written by the window handling the press and read by the post-restart host, as nothing else
/// knows both the restart request and mid-turn state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableRestartNotice {
    /// Names the message this becomes. A host that dies between queuing that
    /// message and retiring this record finds the message already recorded
    /// under the same name and queues nothing a second time.
    pub id: String,
    /// SeedDesk session where the restart was requested; a host still in this same session delivers
    /// nothing because the restart has not happened yet.
    pub session: String,
    /// Which model to put the message in front of — the chat's own, or in a
    /// mixed chat the one that held the turn the restart ended.
    pub model: AgentModel,
    pub recorded_at_unix_ms: u64,
}

impl DurableRestartNotice {
    pub fn new(session: &str, model: AgentModel) -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            session: session.to_owned(),
            model,
            recorded_at_unix_ms: now_unix_ms(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        crate::validate_chat_identity(&self.id)
            .context("restart notice identity is not a bounded lowercase name")?;
        ensure!(
            !self.session.is_empty()
                && self.session.len() <= MAX_RESTART_SESSION_BYTES
                && self.session.chars().all(|byte| byte.is_ascii_graphic()),
            "restart notice session identity exceeds its bound"
        );
        Ok(())
    }
}

/// The session this process belongs to, as the desktop names it for every
/// program it starts. Absent outside a SeedDesk session, where nothing can
/// say whether a restart has happened and no notice is written or delivered.
pub fn current_seeddesk_session() -> Option<String> {
    #[cfg(any(test, feature = "test-support"))]
    let session = match test_session() {
        Some(session) => session,
        None => std::env::var(seeddesk_core::diagnostics::RUN_ID_ENV).ok()?,
    };
    #[cfg(not(any(test, feature = "test-support")))]
    let session = std::env::var(seeddesk_core::diagnostics::RUN_ID_ENV).ok()?;
    (!session.is_empty()
        && session.len() <= MAX_RESTART_SESSION_BYTES
        && session.chars().all(|byte| byte.is_ascii_graphic()))
    .then_some(session)
}

/// In-process test session override, avoiding unsafe env::set_var in multithreaded test processes.
#[cfg(any(test, feature = "test-support"))]
static TEST_SESSION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
pub fn name_test_session(run_id: &str) {
    *TEST_SESSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(run_id.to_owned());
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_session() -> Option<String> {
    TEST_SESSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

impl ValidatedSidecar for DurableRestartNotice {
    const SUFFIX: &'static str = CHAT_RESTART_NOTICE_SUFFIX;
    const REMOVE_LABEL: &'static str = "restart notice";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }

    fn oversize_error() -> String {
        "restart notice exceeds the sidecar limit".to_owned()
    }
}

impl ChatStore {
    pub fn restart_notice_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<DurableRestartNotice>(identity)
    }

    pub fn read_restart_notice(&self, identity: &str) -> Result<Option<DurableRestartNotice>> {
        self.read_validated_sidecar(identity)
    }

    pub fn write_restart_notice(
        &self,
        identity: &str,
        record: &DurableRestartNotice,
    ) -> Result<()> {
        self.write_validated_sidecar(identity, record, false)
    }

    pub fn clear_restart_notice(&self, identity: &str) -> Result<()> {
        self.clear_validated_sidecar::<DurableRestartNotice>(identity, false)
    }

    /// Lists chats holding a restart notice; read once at window startup to reconcile chats
    /// interrupted by a restart.
    pub fn list_restart_notices(&self) -> Result<Vec<String>> {
        self.list_sidecar_chats(CHAT_RESTART_NOTICE_SUFFIX)
            .with_context(|| {
                format!(
                    "list the chat store {} for restart notices",
                    self.directory.display()
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    fn notice(session: &str) -> DurableRestartNotice {
        DurableRestartNotice::new(session, AgentModel::ClaudeOpus)
    }

    #[test]
    fn a_notice_round_trips_through_its_sidecar() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000001";
        assert_eq!(store.read_restart_notice(identity).unwrap(), None);
        let written = notice("run-1");
        store.write_restart_notice(identity, &written).unwrap();
        assert_eq!(
            store.read_restart_notice(identity).unwrap(),
            Some(written.clone())
        );
        assert_eq!(store.list_restart_notices().unwrap(), vec![identity]);
        store.clear_restart_notice(identity).unwrap();
        assert_eq!(store.read_restart_notice(identity).unwrap(), None);
        assert!(store.list_restart_notices().unwrap().is_empty());
        // Retiring a notice nothing holds is how every delivery path ends,
        // including the ones a crash already retired.
        store.clear_restart_notice(identity).unwrap();
    }

    #[test]
    fn a_notice_no_session_can_be_named_in_is_refused() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000002";
        let mut empty = notice("");
        assert!(empty.validate().is_err());
        assert!(store.write_restart_notice(identity, &empty).is_err());
        empty.session = "a".repeat(MAX_RESTART_SESSION_BYTES + 1);
        assert!(store.write_restart_notice(identity, &empty).is_err());
        empty.session = "has a space".to_owned();
        assert!(store.write_restart_notice(identity, &empty).is_err());
        let mut renamed = notice("run-1");
        renamed.id = "not-a-bounded-name".to_owned();
        assert!(store.write_restart_notice(identity, &renamed).is_err());
        assert_eq!(store.read_restart_notice(identity).unwrap(), None);
    }

    #[test]
    fn listing_ignores_everything_that_is_not_a_chat_notice() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000003";
        store
            .write_restart_notice(identity, &notice("run-1"))
            .unwrap();
        seeddesk_atomic_file::write(store.directory.join("not-a-chat.restart-notice-v1"), b"{}")
            .unwrap();
        seeddesk_atomic_file::write(
            store
                .directory
                .join(format!("{identity}.some-other-sidecar")),
            b"{}",
        )
        .unwrap();
        assert_eq!(store.list_restart_notices().unwrap(), vec![identity]);
    }

    #[test]
    fn listing_keeps_every_notice_beyond_the_old_quota_in_identity_order() {
        let (_temporary, store) = test_chat_store();
        let mut expected = Vec::new();
        for number in (1..=300).rev() {
            let identity = format!("{number:032x}");
            store
                .write_restart_notice(&identity, &notice("run-1"))
                .unwrap();
            expected.push(identity);
        }
        for name in [
            "other.provider-v1",
            "not-a-chat.restart-notice-v1",
            "abc.restart-notice-v1",
            "ABCDEF0123456789ABCDEF0123456789.restart-notice-v1",
        ] {
            seeddesk_atomic_file::write(store.directory.join(name), b"unrelated or malformed")
                .unwrap();
        }
        expected.sort();
        assert_eq!(store.list_restart_notices().unwrap(), expected);
    }

    #[test]
    fn a_damaged_notice_is_an_error_rather_than_a_silent_absence() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000004";
        seeddesk_atomic_file::write(store.restart_notice_path(identity), b"{\"id\":").unwrap();
        assert!(store.read_restart_notice(identity).is_err());
    }
}

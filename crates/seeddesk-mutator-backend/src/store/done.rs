//! Sidecar `<identity>.done-v1` is shared by the chat's host and windows; writes read-modify-write
//! under the lifecycle claim (`WorkspaceMergeMarker`).
//! Prevents a landing seen in one process from restoring a mark just cleared for a new message in
//! another.

use super::*;
use crate::done::ChatDone;
use anyhow::Result;
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use std::path::PathBuf;

pub const CHAT_DONE_SUFFIX: &str = ".done-v1";

impl ValidatedSidecar for ChatDone {
    const SUFFIX: &'static str = CHAT_DONE_SUFFIX;
    const REMOVE_LABEL: &'static str = "chat done mark";

    fn validate_sidecar(&self) -> Result<()> {
        self.validate()
    }
}

impl ChatStore {
    pub fn done_path(&self, identity: &str) -> PathBuf {
        self.validated_sidecar_path::<ChatDone>(identity)
    }

    /// The chat's done mark, or `None` while it has none. A mark that cannot
    /// be read or is not one a writer produces reads as none, because a bad
    /// sidecar must never call a chat finished.
    pub fn read_chat_done(&self, identity: &str) -> Option<ChatDone> {
        self.read_validated_sidecar(identity).ok().flatten()
    }

    pub fn write_chat_done(&self, identity: &str, done: Option<&ChatDone>) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        let _lifecycle = self
            .claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceMergeMarker)?;
        self.replace_chat_done_locked(identity, done)
    }

    /// Take the mark away because a message is about to reach the chat's
    /// agent, answering whether there was one. A chat without a mark, which
    /// is nearly every message, takes no claim.
    pub fn clear_chat_done(&self, identity: &str) -> Result<bool> {
        crate::validate_chat_identity(identity)?;
        if !self.done_path(identity).exists() {
            return Ok(false);
        }
        let _lifecycle = self
            .claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceMergeMarker)?;
        if !self.done_path(identity).exists() {
            return Ok(false);
        }
        self.replace_chat_done_locked(identity, None)?;
        Ok(true)
    }

    /// Marks an agent's waiting done mark as landed. `Some(revision)` fills only a mark bound to
    /// that exact commit; `None` is used by the chat's host after observing all base-branch commits
    /// and fills any waiting mark.
    pub fn record_done_work_landed(
        &self,
        identity: &str,
        revision: Option<&str>,
    ) -> Result<Option<ChatDone>> {
        crate::validate_chat_identity(identity)?;
        let waits = |done: &ChatDone| {
            done.awaits_landing()
                && revision.is_none_or(|revision| done.revision.as_deref() == Some(revision))
        };
        if !self
            .read_chat_done(identity)
            .is_some_and(|done| waits(&done))
        {
            return Ok(None);
        }
        let _lifecycle = self
            .claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceMergeMarker)?;
        let landed = match self.read_chat_done(identity) {
            Some(done) if waits(&done) => done.with_work_landed(),
            _ => return Ok(None),
        };
        self.replace_chat_done_locked(identity, Some(&landed))?;
        Ok(Some(landed))
    }

    fn replace_chat_done_locked(&self, identity: &str, done: Option<&ChatDone>) -> Result<()> {
        let path = self.done_path(identity);
        match done {
            Some(done) => {
                done.validate()?;
                self.replace_sidecar(&path, &serde_json::to_vec(done)?)?;
            }
            None => self.remove_sidecar(&path, ChatDone::REMOVE_LABEL)?,
        }
        self.publish_chat_change(identity);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::done::DoneBy;
    use crate::tests_prelude::*;

    const CHAT: &str = "00000000000000000000000000000d01";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "89abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn a_mark_is_stored_read_and_taken_away() {
        let (_temporary, store) = test_chat_store();
        assert_eq!(store.read_chat_done(CHAT), None);
        assert!(!store.clear_chat_done(CHAT).unwrap());
        let mark = ChatDone::by_agent(5, false, COMMIT);
        store.write_chat_done(CHAT, Some(&mark)).unwrap();
        assert_eq!(store.read_chat_done(CHAT), Some(mark));
        assert!(store.clear_chat_done(CHAT).unwrap());
        assert_eq!(store.read_chat_done(CHAT), None);
        store
            .write_chat_done(CHAT, Some(&ChatDone::by_person(6)))
            .unwrap();
        store.write_chat_done(CHAT, None).unwrap();
        assert_eq!(store.read_chat_done(CHAT), None);
    }

    #[test]
    fn a_landing_fills_only_the_agents_mark_bound_to_its_commit() {
        let (_temporary, store) = test_chat_store();
        store
            .write_chat_done(CHAT, Some(&ChatDone::by_agent(5, false, COMMIT)))
            .unwrap();
        assert_eq!(
            store.record_done_work_landed(CHAT, Some(OTHER)).unwrap(),
            None,
            "a landing of another commit leaves the mark waiting"
        );
        assert!(!store.read_chat_done(CHAT).unwrap().finished());
        let landed = store
            .record_done_work_landed(CHAT, Some(COMMIT))
            .unwrap()
            .expect("the landing of the marked commit fills it");
        assert!(landed.finished());
        assert_eq!(store.read_chat_done(CHAT), Some(landed));

        store
            .write_chat_done(CHAT, Some(&ChatDone::by_agent(7, false, OTHER)))
            .unwrap();
        assert!(
            store
                .record_done_work_landed(CHAT, None)
                .unwrap()
                .is_some_and(|done| done.finished()),
            "the host's empty range fills any waiting mark"
        );

        store
            .write_chat_done(CHAT, Some(&ChatDone::by_person(8)))
            .unwrap();
        assert_eq!(store.record_done_work_landed(CHAT, None).unwrap(), None);
        assert_eq!(
            store.read_chat_done(CHAT).map(|done| done.by),
            Some(DoneBy::Person)
        );
    }

    #[test]
    fn a_landing_never_brings_back_a_mark_taken_away() {
        let (_temporary, store) = test_chat_store();
        store
            .write_chat_done(CHAT, Some(&ChatDone::by_agent(5, false, COMMIT)))
            .unwrap();
        store.clear_chat_done(CHAT).unwrap();
        assert_eq!(
            store.record_done_work_landed(CHAT, Some(COMMIT)).unwrap(),
            None
        );
        assert_eq!(store.read_chat_done(CHAT), None);
    }

    #[test]
    fn a_mark_no_writer_produces_reads_as_none() {
        let (_temporary, store) = test_chat_store();
        for contents in [
            b"not json".as_slice(),
            br#"{"by":"person","at_unix_ms":1,"landed":true}"#,
            br#"{"by":"agent","at_unix_ms":1,"revision":"HEAD"}"#,
        ] {
            seeddesk_atomic_file::write(store.done_path(CHAT), contents).unwrap();
            assert_eq!(
                store.read_chat_done(CHAT),
                None,
                "{}",
                String::from_utf8_lossy(contents)
            );
        }
    }
}

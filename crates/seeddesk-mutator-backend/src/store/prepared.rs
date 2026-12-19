use super::*;
use crate::{ChatFleetRecord, ChatStartAccountsRecord, PreparedFleet, StartAccounts};
use anyhow::{Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

/// Sidecar recording that the merge manager landed a proposal of this chat in canonical.
/// Has no fixed owner (written by whichever window observes landing) and is never removed.
pub const CHAT_MERGED_SUFFIX: &str = ".merged";
/// More than a merged marker can honestly hold: its whole content is one
/// 40-hex canonical commit OID. A larger or malformed file reads as no
/// marker, never as an error.
pub const MAX_CHAT_MERGED_FILE_BYTES: u64 = 256;
/// Sidecar JSON array of unsent prepared messages, written before sending so tasks survive restarts
/// across windows and removed once sent.
/// Has no fixed owner; an invalid or unreadable file stays on disk and surfaces as unreadable.
pub const CHAT_PREPARED_SUFFIX: &str = ".prepared";
/// Sidecar tracking how many chats and which models a prepared opening starts; written before
/// sending, unowned, and removed on open.
/// Stores a plain decimal count when only using the chat's own model (legacy format), or a JSON
/// fleet when extra models are included.
pub const CHAT_STARTS_SUFFIX: &str = ".starts";
/// Bound for a decimal count or JSON object covering all picker models; larger or malformed files
/// fall back to one chat rather than erroring.
pub const MAX_CHAT_STARTS_FILE_BYTES: u64 = 4096;
/// The schema a fleet sidecar is written and read under, so a file this
/// Mutator does not understand costs a chat its fleet rather than being
/// guessed at.
pub const CHAT_STARTS_SCHEMA: u32 = 1;
/// Sidecar mapping each model in a prepared opening to its chosen account, written before the host
/// starts the conversation.
/// Unlike `.starts`, it persists after opening because the host re-reads it whenever the
/// conversation starts afresh.
pub const CHAT_START_ACCOUNTS_SUFFIX: &str = ".start-accounts";
/// The schema a start-accounts sidecar is written and read under. A file this
/// Mutator does not understand costs the chat its choice, which then starts
/// it on whichever account the Mutator picks.
pub const CHAT_START_ACCOUNTS_SCHEMA: u32 = 1;
/// Sidecar recording chat spend; unowned (written by whichever window runs the agents, read by all
/// others).
pub const CHAT_SPEND_SUFFIX: &str = ".spend";
/// More than a spend sidecar can honestly hold: one small JSON object with at
/// most one entry per model. A larger or malformed file is unreadable; its
/// bytes stay preserved and never become an empty balance.
pub const MAX_CHAT_SPEND_FILE_BYTES: u64 = 4096;
#[derive(Debug, PartialEq, Eq)]
pub enum PreparedMessagesRead {
    Loaded(Vec<String>),
    Deferred,
}

pub enum PreparedBytesRead {
    Missing,
    Loaded(Vec<u8>),
    Deferred,
}

impl ChatStore {
    pub fn prepared_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_PREPARED_SUFFIX}"))
    }

    /// Read a regular owned prepared-opening file and validate its format.
    /// An unreadable file remains on disk and is retried by later observations.
    pub fn read_chat_prepared_state(&self, identity: &str) -> PreparedMessagesRead {
        let bytes = match self.read_prepared_bytes(identity) {
            PreparedBytesRead::Missing => return PreparedMessagesRead::Loaded(Vec::new()),
            PreparedBytesRead::Loaded(bytes) => bytes,
            PreparedBytesRead::Deferred => return PreparedMessagesRead::Deferred,
        };
        let messages = match deserialize_content_array::<String>(&bytes) {
            Ok(messages) => messages,
            Err(_) => return PreparedMessagesRead::Deferred,
        };
        let mut sanitized = Vec::new();
        if sanitized.try_reserve_exact(messages.len()).is_err() {
            return PreparedMessagesRead::Deferred;
        }
        for message in messages {
            let message = match try_sanitize_prepared_message(&message) {
                Ok(message) => message,
                Err(_) => return PreparedMessagesRead::Deferred,
            };
            if !message.is_empty() {
                sanitized.push(message);
            }
        }
        PreparedMessagesRead::Loaded(sanitized)
    }

    /// Returns prepared messages in order, or empty if absent or unreadable; never crashes the chat
    /// or returns a partial list.
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_chat_prepared(&self, identity: &str) -> Vec<String> {
        match self.read_chat_prepared_state(identity) {
            PreparedMessagesRead::Loaded(messages) => messages,
            PreparedMessagesRead::Deferred => Vec::new(),
        }
    }

    pub fn read_prepared_bytes(&self, identity: &str) -> PreparedBytesRead {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(self.prepared_path(identity))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return PreparedBytesRead::Missing
            }
            Err(_) => return PreparedBytesRead::Deferred,
        };
        let Ok(metadata) = file.metadata() else {
            return PreparedBytesRead::Deferred;
        };
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            return PreparedBytesRead::Deferred;
        }
        match crate::read_content_bytes(file) {
            Ok(bytes) => PreparedBytesRead::Loaded(bytes),
            Err(_) => PreparedBytesRead::Deferred,
        }
    }

    /// Atomically replaces or clears stored prepared messages so concurrent window reads never
    /// observe a torn list.
    pub fn write_chat_prepared(&self, identity: &str, prepared: &[String]) -> Result<()> {
        let path = self.prepared_path(identity);
        let prepared = prepared
            .iter()
            .filter(|message| !message.is_empty())
            .collect::<Vec<_>>();
        if prepared.is_empty() {
            return self.remove_sidecar(&path, "prepared messages");
        }
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            CrossProcessLockPurpose::WorkspacePreparedMessages,
        )?;
        self.write_chat_prepared_held(
            identity,
            &prepared.into_iter().cloned().collect::<Vec<_>>(),
            &_lifecycle,
        )
    }

    pub fn write_chat_prepared_held(
        &self,
        identity: &str,
        prepared: &[String],
        _claim: &WorkspaceLifecycleClaim,
    ) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        let prepared = prepared
            .iter()
            .filter(|message| !message.is_empty())
            .collect::<Vec<_>>();
        let path = self.prepared_path(identity);
        if prepared.is_empty() {
            return self.remove_sidecar(&path, "prepared messages");
        }
        self.replace_content_json(&path, &prepared)
    }

    pub fn starts_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_STARTS_SUFFIX}"))
    }

    /// Reads the opening fleet (defaulting to one chat on own model if absent or unreadable;
    /// explicit 0 is retained to exclude own model).
    /// Accepts a plain decimal count for own-model-only files and clamps counts at the stepper cap.
    pub fn read_chat_fleet(&self, identity: &str) -> PreparedFleet {
        let Some(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(self.starts_path(identity))
            .ok()
        else {
            return PreparedFleet::default();
        };
        let Ok(metadata) = file.metadata() else {
            return PreparedFleet::default();
        };
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            return PreparedFleet::default();
        }
        let mut bytes = Vec::new();
        if file
            .take(MAX_CHAT_STARTS_FILE_BYTES)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return PreparedFleet::default();
        }
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim();
        if let Ok(own) = text.parse::<usize>() {
            return PreparedFleet {
                own,
                also: Vec::new(),
            }
            .sanitized();
        }
        serde_json::from_str::<ChatFleetRecord>(text)
            .ok()
            .filter(|record| record.schema == CHAT_STARTS_SCHEMA)
            .map_or_else(PreparedFleet::default, |record| {
                PreparedFleet {
                    own: record.starts,
                    also: record.also,
                }
                .sanitized()
            })
    }

    /// Atomically writes or clears the opening fleet; single-model fleets (including explicit 0)
    /// write a plain decimal count for backwards compatibility.
    pub fn write_chat_fleet(&self, identity: &str, fleet: &PreparedFleet) -> Result<()> {
        let path = self.starts_path(identity);
        let fleet = fleet.sanitized();
        if fleet.is_default() {
            return self.remove_sidecar(&path, "chat starts");
        }
        let encoded = if fleet.also.is_empty() {
            fleet.own.to_string().into_bytes()
        } else {
            serde_json::to_vec(&ChatFleetRecord {
                schema: CHAT_STARTS_SCHEMA,
                starts: fleet.own,
                also: fleet.also,
            })
            .context("encode a chat's prepared fleet")?
        };
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(&path, &encoded)
    }

    pub fn start_accounts_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_START_ACCOUNTS_SUFFIX}"))
    }

    /// Reads per-model start accounts, falling back to no choice (Mutator default) if unreadable so
    /// the chat is never blocked.
    pub fn read_chat_start_accounts(&self, identity: &str) -> StartAccounts {
        match self.read_sidecar::<ChatStartAccountsRecord>(&self.start_accounts_path(identity)) {
            Ok(Some(record)) if record.schema == CHAT_START_ACCOUNTS_SCHEMA => StartAccounts {
                accounts: record.accounts,
            }
            .sanitized(),
            Ok(_) | Err(_) => StartAccounts::default(),
        }
    }

    /// Atomically writes or clears per-model start accounts so the starting host never reads a torn
    /// choice.
    pub fn write_chat_start_accounts(
        &self,
        identity: &str,
        accounts: &StartAccounts,
    ) -> Result<()> {
        let path = self.start_accounts_path(identity);
        let accounts = accounts.sanitized();
        if accounts.is_empty() {
            return self.remove_sidecar(&path, "chat start accounts");
        }
        let encoded = serde_json::to_vec(&ChatStartAccountsRecord {
            schema: CHAT_START_ACCOUNTS_SCHEMA,
            accounts: accounts.accounts,
        })
        .context("encode a chat's start accounts")?;
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        self.replace_sidecar(&path, &encoded)
    }

    pub fn merged_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_MERGED_SUFFIX}"))
    }

    /// Returns the landed canonical commit OID, or `None` if absent or malformed (costing only the
    /// Canon badge, never the chat).
    pub fn read_chat_merged(&self, identity: &str) -> Option<String> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(self.merged_path(identity))
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX_CHAT_MERGED_FILE_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        let oid = String::from_utf8_lossy(&bytes).trim().to_owned();
        (matches!(oid.len(), 40 | 64)
            && oid
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .then_some(oid)
    }

    /// Atomically records the latest landed canonical OID; there is deliberately no way to clear
    /// this marker.
    #[cfg(any(test, feature = "test-support"))]
    pub fn write_chat_merged(&self, identity: &str, canonical_oid: &str) -> Result<()> {
        let path = self.merged_path(identity);
        let _lifecycle = self
            .claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceMergeMarker)?;
        self.replace_sidecar(&path, canonical_oid.as_bytes())
    }

    /// Recheck under the lifecycle lock so a stale worker answer cannot overwrite a newer landing.
    pub fn write_chat_merged_if_unchanged(
        &self,
        identity: &str,
        canonical_oid: &str,
        previous_oid: Option<&str>,
    ) -> Result<bool> {
        let _lifecycle = self
            .claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceMergeMarker)?;
        let current = self.read_chat_merged(identity);
        if current.as_deref() == Some(canonical_oid) {
            return Ok(true);
        }
        if current.as_deref() != previous_oid {
            return Ok(false);
        }
        self.replace_sidecar(&self.merged_path(identity), canonical_oid.as_bytes())?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn prepared_arrays_have_no_message_count_limit() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000011";
        let exact = vec![String::new(); 64];
        seeddesk_atomic_file::write(
            store.prepared_path(uuid),
            serde_json::to_vec(&exact).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.read_chat_prepared_state(uuid),
            PreparedMessagesRead::Loaded(Vec::new()),
            "sanitizing legitimately removes every empty entry"
        );

        let too_many = vec![String::new(); 100_000];
        let encoded = serde_json::to_vec(&too_many).unwrap();
        seeddesk_atomic_file::write(store.prepared_path(uuid), &encoded).unwrap();
        assert_eq!(
            store.read_chat_prepared_state(uuid),
            PreparedMessagesRead::Loaded(Vec::new()),
            "every entry is decoded before empty messages are removed"
        );
        assert_eq!(fs::read(store.prepared_path(uuid)).unwrap(), encoded);
    }

    #[test]
    fn prepared_arrays_fail_closed_on_malformed_trailing_or_scalar_json() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000012";
        for malformed in [
            br#"["complete",]"#.as_slice(),
            br#"["complete"] trailing"#.as_slice(),
            br#"["complete""#.as_slice(),
        ] {
            seeddesk_atomic_file::write(store.prepared_path(uuid), malformed).unwrap();
            assert_eq!(
                store.read_chat_prepared_state(uuid),
                PreparedMessagesRead::Deferred,
                "damaged state is never partially accepted"
            );
            assert_eq!(fs::read(store.prepared_path(uuid)).unwrap(), malformed);
        }
        for scalar in ["  keep 🦀 全部 \n", "[section] keep this task"] {
            seeddesk_atomic_file::write(store.prepared_path(uuid), scalar).unwrap();
            assert_eq!(
                store.read_chat_prepared_state(uuid),
                PreparedMessagesRead::Deferred
            );
        }
    }
}

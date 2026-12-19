use super::*;
use crate::{
    validate_chat_identity, validate_durable_diagnostic_request,
    validate_durable_prepared_chat_request, ChatAgent, DurableDiagnosticRequest,
    DurablePreparedChatRequest,
};
use anyhow::{ensure, Context, Result};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};

pub const CHAT_PREPARE_CHAT_SUFFIX: &str = ".prepare-chat-v1";
pub const CHAT_DIAGNOSTIC_SUFFIX: &str = ".diagnostic-v1";
/// Sized for 256 KiB raw snapshots under worst-case 6x JSON escaping plus request metadata.
pub const MAX_DIAGNOSTIC_TRANSACTION_BYTES: u64 = 2 * 1024 * 1024;
/// Read opened fd without revalidating path or link count, as host replacement/unlink may remove
/// the name mid-read.
fn read_private_transaction<T: serde::de::DeserializeOwned>(
    path: &std::path::Path,
    label: &str,
    limit: u64,
    opened: impl FnOnce(),
) -> Result<Option<T>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open {label} transaction {}", path.display()))
        }
    };
    opened();
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label} transaction {}", path.display()))?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.nlink() <= 1
            && metadata.permissions().mode() & 0o077 == 0,
        "{label} transaction {} is not one private owned regular file",
        path.display()
    );
    ensure!(
        metadata.len() <= limit,
        "{label} transaction {} exceeds its {limit} byte limit",
        path.display()
    );
    let bytes = crate::read_content_bytes(file.take(limit.saturating_add(1)))
        .with_context(|| format!("read {label} transaction {}", path.display()))?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{label} transaction {} exceeds its {limit} byte limit",
        path.display()
    );
    serde_json::from_slice(&bytes)
        .map(Some)
        .with_context(|| format!("decode {label} transaction {}", path.display()))
}

impl ChatStore {
    /// Read the large per-chat prepared-opening envelope (exempt from the 4 KiB sidecar cap), while
    /// keeping the owned regular-file, no-symlink, and direct-child checks.
    pub fn read_prepared_chat_request(
        &self,
        identity: &str,
    ) -> Result<Option<DurablePreparedChatRequest>> {
        validate_chat_identity(identity)?;
        let path = self.prepare_chat_path(identity);
        ensure!(
            path.parent() == Some(self.directory.as_path()),
            "prepare-chat transaction must live directly in the chat store"
        );
        let Some(request) = read_private_transaction(&path, "prepare-chat", u64::MAX, || {})?
        else {
            return Ok(None);
        };
        validate_durable_prepared_chat_request(&request, identity)?;
        Ok(Some(request))
    }

    pub fn write_prepared_chat_request(
        &self,
        identity: &str,
        request: &DurablePreparedChatRequest,
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        validate_durable_prepared_chat_request(request, identity)?;
        self.replace_content_json(&self.prepare_chat_path(identity), request)
    }

    pub fn clear_prepared_chat_request(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        self.remove_sidecar(
            &self.prepare_chat_path(identity),
            "prepare-chat transaction",
        )
    }

    /// Read the private envelope holding one exact frozen diagnostic request.
    /// It is deliberately separate from ordinary small sidecars because the
    /// bounded snapshot itself may be 256 KiB before JSON escaping.
    pub fn read_diagnostic_request(
        &self,
        identity: &str,
    ) -> Result<Option<DurableDiagnosticRequest>> {
        validate_chat_identity(identity)?;
        let path = self.diagnostic_path(identity);
        ensure!(
            path.parent() == Some(self.directory.as_path()),
            "diagnostic transaction must live directly in the chat store"
        );
        let Some(request) =
            read_private_transaction(&path, "diagnostic", MAX_DIAGNOSTIC_TRANSACTION_BYTES, || {})?
        else {
            return Ok(None);
        };
        validate_durable_diagnostic_request(&request, identity)?;
        Ok(Some(request))
    }

    pub fn write_diagnostic_request(
        &self,
        identity: &str,
        request: &DurableDiagnosticRequest,
    ) -> Result<()> {
        validate_chat_identity(identity)?;
        validate_durable_diagnostic_request(request, identity)?;
        let mut contents =
            serde_json::to_vec(request).context("encode durable diagnostic transaction")?;
        contents.push(b'\n');
        ensure!(
            contents.len() as u64 <= MAX_DIAGNOSTIC_TRANSACTION_BYTES,
            "encoded diagnostic transaction exceeds its {} byte limit",
            MAX_DIAGNOSTIC_TRANSACTION_BYTES
        );
        self.replace_sidecar(&self.diagnostic_path(identity), &contents)
    }

    pub fn clear_diagnostic_request(&self, identity: &str) -> Result<()> {
        validate_chat_identity(identity)?;
        self.remove_sidecar(&self.diagnostic_path(identity), "diagnostic transaction")
    }

    /// Preserves session identity even before a visible answer, because a first-turn provider may
    /// invoke this tool mid-turn.
    pub fn restore_prepared_chat_source_session(
        &self,
        request: &DurablePreparedChatRequest,
    ) -> Result<()> {
        match request.source_agent {
            ChatAgent::Single { model } => {
                ensure!(
                    model == request.source_model,
                    "Prepare-chat source model does not match its single-agent chat"
                );
                self.write_agent_session(&request.source_chat, &request.source_session)?;
            }
            ChatAgent::Mixed => {
                let mut roster = self.read_mixed_roster(&request.source_chat)?;
                let member = roster.entry(request.source_model);
                match member.session.as_deref() {
                    Some(recorded) => ensure!(
                        recorded == request.source_session.id,
                        "Prepare-chat source conversation conflicts with its mixed roster"
                    ),
                    None => {
                        member.session = Some(request.source_session.id.clone());
                        self.write_mixed_roster(&request.source_chat, &roster)?;
                    }
                }
            }
        }
        self.ensure_sidecars_durable()
            .context("fence the Prepare-chat source conversation")
    }

    /// Re-establish the exact provider conversation captured before a raw
    /// diagnostic wait was allowed to outlive its provider process.
    pub fn restore_diagnostic_source_session(
        &self,
        request: &DurableDiagnosticRequest,
    ) -> Result<()> {
        match request.source_agent {
            ChatAgent::Single { model } => {
                ensure!(
                    model == request.source_model,
                    "diagnostic source model does not match its single-agent chat"
                );
                self.write_agent_session(&request.source_chat, &request.source_session)?;
            }
            ChatAgent::Mixed => {
                let mut roster = self.read_mixed_roster(&request.source_chat)?;
                let member = roster.entry(request.source_model);
                match member.session.as_deref() {
                    Some(recorded) => ensure!(
                        recorded == request.source_session.id,
                        "diagnostic source conversation conflicts with its mixed roster"
                    ),
                    None => {
                        member.session = Some(request.source_session.id.clone());
                        self.write_mixed_roster(&request.source_chat, &roster)?;
                    }
                }
            }
        }
        self.ensure_sidecars_durable()
            .context("fence the diagnostic source conversation")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_chat_store;
    use serde_json::{json, Value};
    use std::fs;

    const CHAT: &str = "22222222222222222222222222222222";

    #[test]
    fn a_transaction_retired_or_replaced_after_open_keeps_its_complete_contents() {
        let (_temporary, store) = test_chat_store();
        for path in [store.diagnostic_path(CHAT), store.prepare_chat_path(CHAT)] {
            store
                .replace_sidecar(&path, br#"{"version":"first"}"#)
                .unwrap();
            let retired: Option<Value> =
                read_private_transaction(&path, "diagnostic", 1024, || {
                    fs::remove_file(&path).unwrap();
                })
                .unwrap();
            assert_eq!(retired, Some(json!({"version": "first"})));
            assert_eq!(
                read_private_transaction::<Value>(&path, "diagnostic", 1024, || {}).unwrap(),
                None
            );
            store
                .replace_sidecar(&path, br#"{"version":"first"}"#)
                .unwrap();
            let replaced: Option<Value> =
                read_private_transaction(&path, "diagnostic", 1024, || {
                    store
                        .replace_sidecar(&path, br#"{"version":"second"}"#)
                        .unwrap();
                })
                .unwrap();
            assert_eq!(replaced, Some(json!({"version":"first"})));
            assert_eq!(
                read_private_transaction::<Value>(&path, "diagnostic", 1024, || {}).unwrap(),
                Some(json!({"version":"second"}))
            );
        }
    }

    #[test]
    fn a_private_transaction_still_refuses_aliases_public_permissions_and_oversize_contents() {
        let (_temporary, store) = test_chat_store();
        let path = store.diagnostic_path(CHAT);
        store
            .replace_sidecar(&path, br#"{"version":"first"}"#)
            .unwrap();
        assert!(read_private_transaction::<Value>(&path, "diagnostic", 1, || {}).is_err());
        let alias = store.directory.join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(read_private_transaction::<Value>(&path, "diagnostic", 1024, || {}).is_err());
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert!(read_private_transaction::<Value>(&alias, "diagnostic", 1024, || {}).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_private_transaction::<Value>(&path, "diagnostic", 1024, || {}).is_err());
    }
}

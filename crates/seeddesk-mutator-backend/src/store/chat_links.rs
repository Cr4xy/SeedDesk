use super::*;
use crate::chat_links::{ChatLinks, MAX_LINK_MESSAGE, MAX_PERSON_LINKS};
use crate::{is_chat_identity, validate_chat_identity};
use anyhow::{Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use std::{collections::BTreeSet, io, path::PathBuf};

/// The sidecar holding the chats the person linked with a chat by dragging
/// them into a message they wrote into it (`crate::chat_links`).
const CHAT_LINKS_SUFFIX: &str = ".chat-links-v1";
/// More than the most links a chat holds, each with its message, can take.
const MAX_CHAT_LINKS_FILE_BYTES: u64 = (MAX_PERSON_LINKS * (MAX_LINK_MESSAGE + 256)) as u64;

impl ChatStore {
    pub fn chat_links_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_LINKS_SUFFIX}"))
    }

    /// The chats the person linked with `identity`, none when they linked
    /// none. A sidecar that exists but cannot be trusted is an error, which
    /// every reader takes to link nothing.
    pub fn read_chat_links(&self, identity: &str) -> Result<ChatLinks> {
        validate_chat_identity(identity)?;
        let bytes = match crate::read_bounded_owned_file(
            &self.chat_links_path(identity),
            MAX_CHAT_LINKS_FILE_BYTES,
            "chat links",
        ) {
            Ok(bytes) => bytes,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(ChatLinks::default())
            }
            Err(error) => return Err(error),
        };
        let links: ChatLinks = serde_json::from_slice(&bytes).context("read the chat links")?;
        links.validate(identity)?;
        Ok(links)
    }

    /// Appends person-made links from `message` at `at_unix_ms` and returns whether anything
    /// changed. Links only accumulate and are never removed once recorded.
    pub fn record_person_links(
        &self,
        identity: &str,
        linked: &[String],
        message: &str,
        at_unix_ms: u64,
    ) -> Result<bool> {
        validate_chat_identity(identity)?;
        let _lifecycle =
            self.claim_retained_chat_write(identity, CrossProcessLockPurpose::WorkspaceChatStarts)?;
        let mut links = self.read_chat_links(identity)?;
        if !links.link(identity, linked, message, at_unix_ms)? {
            return Ok(false);
        }
        links.validate(identity)?;
        self.replace_sidecar(
            &self.chat_links_path(identity),
            &crate::encode_content_json(&links)?,
        )?;
        self.ensure_sidecars_durable()?;
        Ok(true)
    }

    /// Every chat holding a descent marker or links the person made: the
    /// chats whose records draw the links between chats
    /// (`crate::chat_links::link_between`), found in one listing of the store.
    pub fn chats_with_link_records(&self) -> Result<BTreeSet<String>> {
        let mut chats = BTreeSet::new();
        for entry in std::fs::read_dir(&self.directory)
            .with_context(|| format!("list chat store {}", self.directory.display()))?
        {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(identity) = name.to_str().and_then(|name| {
                name.strip_suffix(CHAT_SPAWNED_BY_SUFFIX)
                    .or_else(|| name.strip_suffix(CHAT_LINKS_SUFFIX))
            }) else {
                continue;
            };
            if is_chat_identity(identity) {
                chats.insert(identity.to_owned());
            }
        }
        Ok(chats)
    }
}

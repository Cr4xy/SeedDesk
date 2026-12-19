use super::*;
use crate::question_routing::{
    MessageOptions, ParentMessage, QuestionRoutingRecord, TerminalMessage, TerminalPreparer,
    MAX_PENDING_TERMINAL_MESSAGES,
};
use crate::questions::{QuestionCard, QuestionOrigin, QuestionState};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::Path,
};

/// The sidecar a chat keeps its part in questions and messages between chats
/// in: the questions it holds for other chats, the messages it wrote to
/// other chats, and the messages from other chats it was handed.
const QUESTION_ROUTING_SUFFIX: &str = ".question-routing-v1";
/// Presence tells windows this host supports inter-chat questions; omit those fields for older
/// hosts.
const QUESTION_ROUTING_HOST_SUFFIX: &str = ".question-routing-host";
/// The terminal conversation that prepared a chat from the command line
/// ([`TerminalPreparer`]), written before the chat can be discovered and
/// never changed: who made a chat does not stop being true.
const TERMINAL_PREPARER_SUFFIX: &str = ".terminal-preparer-v1";
/// Written only by the CLI under write claim; host never mutates it and tracks consumed ids in its
/// own routing record.
const TERMINAL_MESSAGES_SUFFIX: &str = ".terminal-messages-v1";
const MAX_TERMINAL_PREPARER_BYTES: usize = 4 * 1024;
/// The most a chat's waiting terminal messages may take, with their JSON: a
/// control character escapes to six bytes.
const MAX_TERMINAL_MESSAGES_BYTES: usize =
    (crate::question_routing::MAX_CHAT_MESSAGE * 6 + 1024) * MAX_PENDING_TERMINAL_MESSAGES;

fn read_owned_bounded(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    let Some((file, metadata)) = open_owned_sidecar(path, &path.display().to_string())? else {
        return Ok(None);
    };
    ensure!(
        metadata.len() <= limit as u64,
        "{} is not a bounded regular file owned by this user",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "{} exceeds its size limit",
        path.display()
    );
    Ok(Some(bytes))
}

/// Read the opened fd whole without checking ctime/nlink, which atomic rename-replacement updates
/// without touching the open file.
fn read_owned_content(path: &Path) -> Result<Option<Vec<u8>>> {
    read_owned_content_observed(path, || {})
}

/// [`read_owned_content`], running `opened` once the file is open: where a
/// test replaces it.
fn read_owned_content_observed(path: &Path, opened: impl FnOnce()) -> Result<Option<Vec<u8>>> {
    let label = format!("saved questions {}", path.display());
    let Some((file, metadata)) = open_owned_sidecar(path, &label)? else {
        return Ok(None);
    };
    opened();
    let bytes = crate::read_content_bytes(&file).with_context(|| format!("read {label}"))?;
    ensure!(
        bytes.len() as u64 == metadata.len(),
        "{label} changed while it was read"
    );
    Ok(Some(bytes))
}

impl ChatStore {
    fn question_routing_path(&self, identity: &str) -> std::path::PathBuf {
        self.directory
            .join(format!("{identity}{QUESTION_ROUTING_SUFFIX}"))
    }

    pub fn read_question_routing(&self, identity: &str) -> Result<Option<QuestionRoutingRecord>> {
        crate::validate_chat_identity(identity)?;
        let Some(bytes) = read_owned_content(&self.question_routing_path(identity))? else {
            return Ok(None);
        };
        let record: QuestionRoutingRecord =
            serde_json::from_slice(&bytes).context("read the questions between chats")?;
        record.validate()?;
        Ok(Some(record))
    }

    /// Reads initial parent messages on open; the parent outbox remains authoritative until routing
    /// acknowledges each item.
    /// Terminal-prepared chats read from their local terminal-messages inbox instead.
    pub fn parent_messages_for_opening(&self, identity: &str) -> Result<Vec<crate::CarriedNotice>> {
        let Some(parent) = self.read_chat_spawned_by(identity) else {
            return Ok(self
                .pending_terminal_messages(identity)?
                .into_iter()
                .map(|message| crate::CarriedNotice {
                    item: crate::question_routing::chat_message_item(&message.id),
                    text: crate::question_routing::terminal_message_text(&message),
                    after_message: true,
                    prompt: None,
                })
                .collect());
        };
        let messages = self
            .read_question_routing(&parent)?
            .unwrap_or_default()
            .outgoing;
        Ok(messages
            .into_iter()
            .filter(|message| message.chat == identity)
            .map(|message| {
                let message = crate::question_routing::ParentMessage {
                    id: message.id,
                    from: parent.clone(),
                    text: message.text,
                    options: message.options,
                };
                crate::CarriedNotice {
                    item: crate::question_routing::chat_message_item(&message.id),
                    text: crate::question_routing::chat_message_text(
                        &message,
                        &crate::chat_links::ChatLink::Parent,
                        None,
                    ),
                    after_message: true,
                    prompt: None,
                }
            })
            .collect())
    }

    pub fn write_question_routing(
        &self,
        identity: &str,
        record: &QuestionRoutingRecord,
    ) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        record.validate()?;
        let path = self.question_routing_path(identity);
        if record == &QuestionRoutingRecord::default() {
            return match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                _ => self
                    .remove_sidecar(&path, "questions between chats")
                    .and_then(|()| self.ensure_sidecars_durable()),
            };
        }
        let bytes = crate::encode_content_json(record)?;
        self.replace_sidecar(&path, &bytes)?;
        self.ensure_sidecars_durable()
    }

    pub fn terminal_preparer_path(&self, identity: &str) -> std::path::PathBuf {
        self.directory
            .join(format!("{identity}{TERMINAL_PREPARER_SUFFIX}"))
    }

    pub fn terminal_messages_path(&self, identity: &str) -> std::path::PathBuf {
        self.directory
            .join(format!("{identity}{TERMINAL_MESSAGES_SUFFIX}"))
    }

    /// Record the terminal conversation that prepares the chat `identity`.
    /// The command-line preparation writes it before the chat can be
    /// discovered, so no window or host ever sees the chat without it.
    pub fn write_chat_terminal_preparer(
        &self,
        identity: &str,
        preparer: &TerminalPreparer,
    ) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        preparer.validate()?;
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::WorkspaceChatStarts,
        )?;
        self.replace_sidecar(
            &self.terminal_preparer_path(identity),
            &crate::encode_content_json(preparer)?,
        )
    }

    /// The terminal conversation that prepared the chat, if one was
    /// recorded. A record that cannot be read names none, which costs the
    /// terminal its way to write to the chat and nothing else.
    pub fn read_chat_terminal_preparer(&self, identity: &str) -> Option<TerminalPreparer> {
        crate::validate_chat_identity(identity).ok()?;
        let bytes = read_owned_bounded(
            &self.terminal_preparer_path(identity),
            MAX_TERMINAL_PREPARER_BYTES,
        )
        .ok()??;
        let preparer: TerminalPreparer = serde_json::from_slice(&bytes).ok()?;
        preparer.validate().ok()?;
        Some(preparer)
    }

    fn read_terminal_messages(&self, identity: &str) -> Result<Vec<TerminalMessage>> {
        let Some(bytes) = read_owned_bounded(
            &self.terminal_messages_path(identity),
            MAX_TERMINAL_MESSAGES_BYTES,
        )?
        else {
            return Ok(Vec::new());
        };
        let messages: Vec<TerminalMessage> =
            serde_json::from_slice(&bytes).context("read the messages from the terminal")?;
        for message in &messages {
            message.validate()?;
        }
        Ok(messages)
    }

    /// The ids of the messages the chat's host already handed its agent, or
    /// queued for its next turn.
    fn taken_chat_messages(&self, identity: &str) -> Result<BTreeSet<String>> {
        let record = self.read_question_routing(identity)?.unwrap_or_default();
        Ok(record
            .received
            .into_iter()
            .chain(record.queued_updates)
            .collect())
    }

    /// Queues a terminal message (pruning messages already taken by the host) and returns its id.
    /// Assumes caller verified terminal permission; the write claim rejects chats whose deletion
    /// committed.
    pub fn write_terminal_message(
        &self,
        identity: &str,
        text: &str,
        options: &MessageOptions,
    ) -> Result<String> {
        crate::validate_chat_identity(identity)?;
        let message = TerminalMessage {
            id: uuid::Uuid::new_v4().simple().to_string(),
            text: text.to_owned(),
            options: options.clone(),
        };
        message.validate()?;
        let _lifecycle = self.claim_retained_chat_write(
            identity,
            seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::WorkspaceQueuedMessages,
        )?;
        let taken = self.taken_chat_messages(identity)?;
        let mut messages = self.read_terminal_messages(identity)?;
        messages.retain(|waiting| !taken.contains(&waiting.id));
        ensure!(
            messages.len() < MAX_PENDING_TERMINAL_MESSAGES,
            "{} earlier messages from this terminal are still waiting for the chat to read \
             them; wait until it has read some before writing again",
            messages.len()
        );
        messages.push(message.clone());
        let bytes = crate::encode_content_json(&messages)?;
        ensure!(
            bytes.len() <= MAX_TERMINAL_MESSAGES_BYTES,
            "the messages waiting for the chat would exceed their size limit"
        );
        self.replace_sidecar(&self.terminal_messages_path(identity), &bytes)?;
        self.ensure_sidecars_durable()?;
        Ok(message.id)
    }

    /// Returns untaken terminal messages in order, attributed to the recorded terminal preparer;
    /// returns none if no preparer record exists.
    pub fn pending_terminal_messages(&self, identity: &str) -> Result<Vec<ParentMessage>> {
        crate::validate_chat_identity(identity)?;
        let messages = self.read_terminal_messages(identity)?;
        if messages.is_empty() {
            return Ok(Vec::new());
        }
        let Some(preparer) = self.read_chat_terminal_preparer(identity) else {
            return Ok(Vec::new());
        };
        let taken = self.taken_chat_messages(identity)?;
        Ok(messages
            .into_iter()
            .filter(|message| !taken.contains(&message.id))
            .map(|message| ParentMessage {
                id: message.id,
                from: preparer.sender.clone(),
                text: message.text,
                options: message.options,
            })
            .collect())
    }

    pub fn write_question_routing_host(
        &self,
        identity: &str,
        pid: u32,
        start_ticks: u64,
    ) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        self.replace_sidecar(
            &self
                .directory
                .join(format!("{identity}{QUESTION_ROUTING_HOST_SUFFIX}")),
            format!("{pid} {start_ticks}").as_bytes(),
        )
    }

    /// The host process the marker names, if a host left one. A marker that
    /// cannot be read names none, which only ever costs a chat its questions
    /// between chats.
    pub fn read_question_routing_host(&self, identity: &str) -> Option<(u32, u64)> {
        crate::validate_chat_identity(identity).ok()?;
        let bytes = read_owned_bounded(
            &self
                .directory
                .join(format!("{identity}{QUESTION_ROUTING_HOST_SUFFIX}")),
            64,
        )
        .ok()??;
        let text = String::from_utf8(bytes).ok()?;
        let (pid, start_ticks) = text.trim().split_once(' ')?;
        Some((pid.parse().ok()?, start_ticks.parse().ok()?))
    }

    /// The question cards a chat keeps beside its log, read without taking
    /// them over: a window reads the cards of a chat no host runs, and
    /// changes nothing.
    pub fn read_question_cards(&self, identity: &str) -> Result<Vec<QuestionCard>> {
        crate::validate_chat_identity(identity)?;
        let Some(bytes) =
            read_owned_content(&self.directory.join(format!("{identity}.questions")))?
        else {
            return Ok(Vec::new());
        };
        let cards: Vec<QuestionCard> =
            serde_json::from_slice(&bytes).context("read saved questions")?;
        for card in &cards {
            card.validate()?;
        }
        Ok(cards)
    }

    /// Whether the chat has open Mutator questions or outbound answers/messages requiring a running
    /// host (e.g. after a restart).
    /// An unreadable store is treated as having no work.
    pub fn has_question_routing_work(&self, identity: &str) -> bool {
        let open_question = self.read_question_cards(identity).is_ok_and(|cards| {
            cards.iter().any(|card| {
                card.origin == QuestionOrigin::Mutator
                    && (!card.routing.person_notice_chats.is_empty()
                        || card.state == QuestionState::Pending
                        || (matches!(
                            card.state,
                            QuestionState::Answered | QuestionState::Cancelled
                        ) && !card.routing.delivered))
            })
        });
        open_question
            || self
                .read_question_routing(identity)
                .ok()
                .flatten()
                .is_some_and(|record| record.has_outbound_work())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_chat_store;

    const CHAT: &str = "22222222222222222222222222222222";

    /// Guards atomic rename-over-open-file semantics: a reader that already opened the old sidecar
    /// reads it whole while the next open sees the replacement.
    #[test]
    fn a_question_sidecar_replaced_while_it_is_read_reads_as_the_file_it_opened() {
        let (_temporary, store) = test_chat_store();
        let path = store.question_routing_path(CHAT);
        store.replace_sidecar(&path, b"first").unwrap();

        let read = read_owned_content_observed(&path, || {
            store
                .replace_sidecar(&path, b"the longer second version")
                .unwrap();
        })
        .unwrap();
        assert_eq!(read.as_deref(), Some(&b"first"[..]));
        assert_eq!(
            read_owned_content(&path).unwrap().as_deref(),
            Some(&b"the longer second version"[..])
        );

        fs::remove_file(&path).unwrap();
        assert_eq!(read_owned_content(&path).unwrap(), None);
    }
}

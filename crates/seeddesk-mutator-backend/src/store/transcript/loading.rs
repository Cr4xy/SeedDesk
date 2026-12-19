use super::super::*;
use crate::{
    apply_usage_limit_record, now_unix_ms, AgentModel, ChatAgent, ChatMessage, ConversationCore,
    HostCommandIndex, QueuedMessageRecord, RecordedBackend, SoloSince, Speaker, UsageLimitWait,
    SHARED_CHAT_LOG_SCHEMA, SHARED_CHAT_LOG_SUFFIX, SHARED_EARLIEST_READABLE_CHAT_LOG_SCHEMA,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read, Seek},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub const CHAT_LOG_SCHEMA: u32 = SHARED_CHAT_LOG_SCHEMA;
pub const EARLIEST_READABLE_CHAT_LOG_SCHEMA: u32 = SHARED_EARLIEST_READABLE_CHAT_LOG_SCHEMA;
pub const CHAT_LOG_SUFFIX: &str = SHARED_CHAT_LOG_SUFFIX;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatLogHeader {
    pub uuid: String,
    pub chat: u64,
    pub agent: ChatAgent,
    pub branch: String,
    pub worktree: PathBuf,
    pub base_branch: String,
    pub base_oid: String,
    pub workspace_deferred: bool,
    /// The chat's recorded `worktree` is its workspace directory, and its
    /// worktrees are opened on demand below it.
    pub worktrees_on_demand: bool,
    pub created_unix_ms: u64,
    pub repair: Option<MutatorRepairBinding>,
    pub duplicated_from: Option<String>,
    pub duplicated_messages: Option<usize>,
    pub duplicate_request_id: Option<String>,
}

/// Durable record that one Mutator conversation was created to carry a Merge
/// Manager repair: the repair it was created for, at that repair's exact base.
/// Which repair it carries now is the manager's to say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutatorRepairBinding {
    pub operation_id: String,
    pub base_oid: String,
    /// The patch digest a chat a person opened on a stopped repair decision
    /// was created for, before every repair was carried by a chat of its own.
    /// Read from such a chat's history and never written.
    #[serde(default, skip_serializing)]
    pub diff_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeRepairState {
    Pending,
    Concluded,
}
/// Validates through the append FD to avoid rename races; caller must still reject inode swaps or
/// concurrent growth past its length snapshot.
pub fn validate_complete_chat_log_file(
    file: &mut File,
    path: &Path,
    expected_identity: &str,
    length: u64,
) -> Result<()> {
    file.seek(io::SeekFrom::Start(0))
        .with_context(|| format!("rewind chat log {} for validation", path.display()))?;
    let mut remaining = length;
    let mut chunk = [0_u8; 64 * 1024];
    let mut pending = Vec::<u8>::new();
    let mut first = true;
    while remaining != 0 {
        let requested = usize::try_from(remaining.min(chunk.len() as u64))
            .context("chat validation read length fits usize")?;
        let read = file
            .read(&mut chunk[..requested])
            .with_context(|| format!("read chat log {} for validation", path.display()))?;
        ensure!(
            read != 0,
            "chat log {} became shorter while it was validated",
            path.display()
        );
        remaining -= read as u64;
        let mut start = 0;
        while let Some(relative) = chunk[start..read].iter().position(|byte| *byte == b'\n') {
            let newline = start + relative;
            let segment = &chunk[start..newline];
            pending
                .try_reserve_exact(segment.len())
                .context("reserve bounded chat validation line")?;
            pending.extend_from_slice(segment);
            let record = serde_json::from_slice::<TranscriptRecord>(&pending).with_context(|| {
                format!(
                    "cannot resume {expected_identity}: stored chat history {} carries an invalid complete record",
                    path.display()
                )
            })?;
            if first {
                let header = parse_chat_log_header(&record, path)?;
                ensure!(
                    header.uuid == expected_identity,
                    "chat log {} records identity {} instead of {expected_identity}",
                    path.display(),
                    header.uuid
                );
                first = false;
            }
            pending.clear();
            start = newline + 1;
        }
        let suffix = &chunk[start..read];
        pending
            .try_reserve_exact(suffix.len())
            .context("reserve bounded chat validation suffix")?;
        pending.extend_from_slice(suffix);
        if pending.capacity() > 128 * 1024 && pending.is_empty() {
            let _ = try_compact_bytes(&mut pending, 64 * 1024);
        }
    }
    ensure!(!first, "chat log {} has no identity record", path.display());
    ensure!(
        pending.is_empty(),
        "chat log {} ends in an incomplete record",
        path.display()
    );
    Ok(())
}

pub fn parse_chat_log_header(record: &TranscriptRecord, path: &Path) -> Result<ChatLogHeader> {
    let TranscriptRecord::Created {
        schema,
        uuid,
        chat,
        agent,
        backend,
        model,
        branch,
        worktree,
        base_branch,
        base_oid,
        workspace_deferred,
        worktrees_on_demand,
        created_unix_ms,
        repair,
        duplicated_from,
        duplicated_messages,
        duplicate_request_id,
    } = record
    else {
        bail!(
            "chat log {} does not begin with its identity line",
            path.display()
        );
    };
    // Accept all readable historic schemas (`EARLIEST_READABLE_CHAT_LOG_SCHEMA..=CHAT_LOG_SCHEMA`)
    // so upgrades never lose old conversations, while rejecting future schemas we cannot interpret.
    if !(*schema >= EARLIEST_READABLE_CHAT_LOG_SCHEMA && *schema <= CHAT_LOG_SCHEMA) {
        bail!(
            "chat log {} declares schema {schema}; this Mutator reads {EARLIEST_READABLE_CHAT_LOG_SCHEMA} through {CHAT_LOG_SCHEMA}",
            path.display()
        );
    }
    ensure!(
        is_chat_identity(uuid),
        "chat log {} names invalid chat identity {uuid:?}",
        path.display()
    );
    ensure!(*chat > 0, "chat log {} names chat zero", path.display());
    let valid_ref = |reference: &str| {
        !reference.is_empty()
            && reference.len() <= MAX_CHAT_HEADER_REF_BYTES
            && !reference.chars().any(char::is_control)
    };
    ensure!(
        valid_ref(branch) && valid_ref(base_branch),
        "chat log {} names an empty, oversized, or control-bearing branch",
        path.display()
    );
    ensure!(
        worktree.as_os_str().as_bytes().len() <= MAX_CHAT_HEADER_PATH_BYTES
            && worktree.is_absolute(),
        "chat log {} names a non-absolute or oversized worktree path",
        path.display()
    );
    let valid_oid = |oid: &str, bytes: usize| {
        oid.len() == bytes
            && oid
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    ensure!(
        valid_oid(base_oid, 40) || valid_oid(base_oid, 64),
        "chat log {} names invalid base commit {base_oid:?}",
        path.display()
    );
    if let Some(repair) = repair {
        ensure!(
            !repair.operation_id.is_empty()
                && repair.operation_id.len() <= MAX_CHAT_HEADER_OPERATION_BYTES
                && !repair.operation_id.chars().any(char::is_control),
            "chat log {} names an invalid or oversized repair operation",
            path.display()
        );
        ensure!(
            valid_oid(&repair.base_oid, 40) || valid_oid(&repair.base_oid, 64),
            "chat log {} names an invalid repair base commit",
            path.display()
        );
        ensure!(
            repair
                .diff_sha256
                .as_deref()
                .is_none_or(|digest| valid_oid(digest, 64)),
            "chat log {} names an invalid repair diff digest",
            path.display()
        );
    }
    match (duplicated_from, duplicated_messages, duplicate_request_id) {
        (Some(source), Some(_), _) if !is_chat_identity(source) => {
            bail!(
                "chat log {} names invalid duplicate source {source:?}",
                path.display()
            )
        }
        (Some(_), Some(_), Some(request_id))
            if !uuid::Uuid::try_parse(request_id)
                .is_ok_and(|uuid| uuid.hyphenated().to_string() == request_id.as_str()) =>
        {
            bail!(
                "chat log {} names a non-canonical duplicate request UUID",
                path.display()
            )
        }
        (Some(_), Some(_), Some(_)) | (Some(_), Some(_), None) | (None, None, None) => {}
        _ => bail!(
            "chat log {} carries an incomplete duplicate identity",
            path.display()
        ),
    }
    // One field names the agent now; two named it before. A history is read
    // in whichever spelling it was written in, because the log outlives the
    // code that wrote it and refusing an older one loses the conversation.
    let agent = agent
        .or_else(|| legacy_chat_agent(*backend, *model))
        .with_context(|| format!("chat log {} names no agent for its chat", path.display()))?;
    Ok(ChatLogHeader {
        uuid: uuid.clone(),
        chat: *chat,
        agent,
        branch: branch.clone(),
        worktree: worktree.clone(),
        base_branch: base_branch.clone(),
        base_oid: base_oid.clone(),
        workspace_deferred: *workspace_deferred,
        worktrees_on_demand: *worktrees_on_demand,
        created_unix_ms: *created_unix_ms,
        repair: repair.as_deref().cloned(),
        duplicated_from: duplicated_from.clone(),
        duplicated_messages: *duplicated_messages,
        duplicate_request_id: duplicate_request_id.clone(),
    })
}

/// Header-only reader for whole-store crash recovery so duplicate receipt scans avoid replaying
/// every log, while retaining `TranscriptTail`'s owned-file, no-symlink, stable-inode, and
/// bounded-line checks.
pub fn open_chat_log_header(path: &Path) -> Result<Option<ChatLogHeader>> {
    let mut tail = TranscriptTail::open(path)?;
    tail.bound_initial_header();
    let (records, problem) =
        tail.take_complete_lines_with_pending_limit(MAX_CHAT_LOG_HEADER_BYTES + 1);
    let Some(first) = records.first() else {
        if tail.pending.len() >= MAX_CHAT_LOG_HEADER_BYTES {
            bail!(
                "stored chat history {} has no complete identity within {MAX_CHAT_LOG_HEADER_BYTES} bytes",
                path.display()
            );
        }
        return match problem {
            Some(problem) => Err(anyhow::anyhow!(problem)),
            None => Ok(None),
        };
    };
    parse_chat_log_header(first, path).map(Some)
}

#[derive(Debug)]
pub struct LoadedChatLog {
    pub header: ChatLogHeader,
    /// Current active agent (updated if mixed or retargeted before first turn); runtime uses this,
    /// whereas duplicate receipt matching uses `header.agent`.
    pub agent: ChatAgent,
    /// Where a chat that was mixed became solo again, while it still is.
    pub solo: Option<SoloSince>,
    pub messages: Vec<ChatMessage>,
    /// The latest unresolved provider-capacity marker in the complete log.
    /// This is derived while every record is replayed, before old messages
    /// are trimmed from the bounded rendering projection.
    pub usage_limit: Option<UsageLimitWait>,
    pub host_command_index: HostCommandIndex,
    pub classification_notice_revisions: BTreeSet<String>,
    pub transcript_base: usize,
    pub past_transcript_marks: Vec<(usize, crate::TranscriptMarkKind)>,
    pub truncated_transcript_ordinals: BTreeSet<usize>,
    pub has_agent_input_ever: bool,
    pub has_spoken_ever: bool,
    pub has_answered_ever: bool,
    pub has_replied_ever: bool,
    pub spoken_title: Option<String>,
    pub transcript_messages_total: usize,
    pub tail: TranscriptTail,
}

/// Open one stored chat log. `Ok(None)` means the file exists but its
/// identity line is not complete yet — the owner is mid-creation and the
/// reader simply looks again on its next poll.
pub fn open_chat_log(path: &Path) -> Result<Option<LoadedChatLog>> {
    open_chat_log_internal(path, usize::MAX, true)
}

pub fn open_chat_log_with_pending_limit(
    path: &Path,
    pending_limit: usize,
) -> Result<Option<LoadedChatLog>> {
    open_chat_log_internal(path, pending_limit, false)
}

pub fn open_chat_log_internal(
    path: &Path,
    pending_limit: usize,
    drain_immediate_work: bool,
) -> Result<Option<LoadedChatLog>> {
    let mut tail = TranscriptTail::open(path)?;
    tail.bound_initial_header();
    let (records, mut problem) = tail.take_complete_lines_with_pending_limit(pending_limit);
    let Some((first, rest)) = records.split_first() else {
        if tail.pending.len() >= MAX_CHAT_LOG_HEADER_BYTES {
            bail!(
                "stored chat history {} has no complete identity within {MAX_CHAT_LOG_HEADER_BYTES} bytes",
                path.display()
            );
        }
        return match problem {
            Some(problem) => Err(anyhow::anyhow!(problem)),
            None => Ok(None),
        };
    };
    let header = parse_chat_log_header(first, path)?;
    let mut core = ConversationCore::new(header.agent);
    let mut usage_limit = None;
    for record in rest {
        apply_usage_limit_record(&mut usage_limit, record);
        core.apply_record(record);
    }
    while drain_immediate_work && problem.is_none() && tail.has_immediate_work()? {
        let progress = tail.progress_stamp();
        let (records, next_problem) = tail.take_complete_lines_with_pending_limit(pending_limit);
        for record in &records {
            apply_usage_limit_record(&mut usage_limit, record);
            core.apply_record(record);
        }
        if next_problem.is_some() {
            problem = next_problem;
            break;
        }
        if records.is_empty() && !tail.has_immediate_work()? {
            break;
        }
        if records.is_empty() && tail.progress_stamp() == progress {
            break;
        }
    }
    if let Some(problem) = problem {
        core.messages.push(ChatMessage {
            speaker: Speaker::System,
            text: format!("Error: {problem}"),
            item_id: None,
            model: None,
            at_unix_ms: Some(now_unix_ms()),
        });
    }
    let ConversationCore {
        agent,
        solo,
        messages,
        host_command_index,
        classification_notice_revisions,
        transcript_base,
        past_transcript_marks,
        truncated_transcript_ordinals,
        has_agent_input_ever,
        has_spoken_ever,
        has_answered_ever,
        has_replied_ever,
        spoken_title,
        transcript_messages_total,
        ..
    } = core;
    Ok(Some(LoadedChatLog {
        header,
        agent,
        solo,
        messages,
        usage_limit,
        host_command_index,
        classification_notice_revisions,
        transcript_base,
        past_transcript_marks,
        truncated_transcript_ordinals,
        has_agent_input_ever,
        has_spoken_ever,
        has_answered_ever,
        has_replied_ever,
        spoken_title,
        transcript_messages_total,
        tail,
    }))
}

/// Scans the full log for pending IDs; compares payloads after sanitize_prepared_message
/// normalization because the outbox stores sanitized text while the transcript keeps raw bytes.
pub fn reconcile_queued_transcript_operations(
    path: &Path,
    identity: &str,
    queued: &mut [QueuedMessageRecord],
) -> Result<bool> {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ExpectedSpeaker {
        User,
        Instruction,
    }

    let mut expected = BTreeMap::<String, (ExpectedSpeaker, String, usize)>::new();
    for record in queued.iter() {
        let (item, speaker, text) = match record {
            QueuedMessageRecord::User { item, text, .. } => (item, ExpectedSpeaker::User, text),
            QueuedMessageRecord::Instruction { item, text, .. } => {
                (item, ExpectedSpeaker::Instruction, text)
            }
            QueuedMessageRecord::Handover { .. } => continue,
        };
        expected.insert(item.clone(), (speaker, text.clone(), 0));
    }
    if expected.is_empty() {
        return Ok(false);
    }

    let mut tail = TranscriptTail::open(path)?;
    tail.bound_initial_header();
    let mut first = true;
    loop {
        let (records, problem) = tail.take_complete_lines();
        for record in records {
            if first {
                let header = parse_chat_log_header(&record, path)?;
                ensure!(
                    header.uuid == identity,
                    "chat log {} records identity {}, expected {identity}",
                    path.display(),
                    header.uuid
                );
                first = false;
                continue;
            }
            let (item, speaker, text) = match &record {
                TranscriptRecord::User { item, text, .. } => (item, ExpectedSpeaker::User, text),
                TranscriptRecord::Instruction { item, text, .. } => {
                    (item, ExpectedSpeaker::Instruction, text)
                }
                _ => continue,
            };
            let Some(item) = item.as_deref() else {
                continue;
            };
            if let Some((expected_speaker, expected_text, occurrences)) = expected.get_mut(item) {
                ensure!(
                    *expected_speaker == speaker
                        && *expected_text == sanitize_prepared_message(text),
                    "queued stable identifier {item:?} conflicts with its durable transcript record"
                );
                *occurrences = occurrences.saturating_add(1);
                ensure!(
                    *occurrences == 1,
                    "durable transcript repeats queued stable identifier {item:?}"
                );
            }
        }
        if let Some(problem) = problem {
            bail!(
                "cannot reconcile queued messages with {}: {problem}",
                path.display()
            );
        }
        if !tail.has_immediate_work()? {
            break;
        }
    }
    ensure!(
        !first,
        "chat log {} has no complete identity record",
        path.display()
    );

    let mut changed = false;
    for record in queued {
        let (item, recorded) = match record {
            QueuedMessageRecord::User { item, recorded, .. }
            | QueuedMessageRecord::Instruction { item, recorded, .. } => (item, recorded),
            QueuedMessageRecord::Handover { .. } => continue,
        };
        let found = expected
            .get(item)
            .is_some_and(|(_, _, occurrences)| *occurrences == 1);
        ensure!(
            !*recorded || found,
            "queued stable identifier {item:?} claims a transcript record that is absent"
        );
        if found && !*recorded {
            *recorded = true;
            changed = true;
        }
    }
    Ok(changed)
}

/// Reconstruct initial agent for pre-`agent` logs: maps `(backend, None)` to that backend's
/// flagship (first) default model rather than treating the chat as mixed.
pub fn legacy_chat_agent(
    backend: Option<RecordedBackend>,
    model: Option<AgentModel>,
) -> Option<ChatAgent> {
    match (backend, model) {
        (_, Some(model)) => Some(ChatAgent::chosen(model)),
        (Some(RecordedBackend::RetiredCursor), None) => {
            Some(ChatAgent::chosen(AgentModel::CursorSol))
        }
        (Some(backend), None) => AgentModel::ALL
            .into_iter()
            .find(|model| model.recorded_backend() == backend)
            .map(ChatAgent::chosen),
        (None, None) => Some(ChatAgent::Mixed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn chat_headers_reject_oversized_retained_metadata_before_catalog_admission() {
        let path = Path::new("/store/chat.jsonl");
        let uuid = "0123456789abcdef0123456789abcdef";

        let mut branch = test_created_record(uuid, 1);
        let TranscriptRecord::Created { branch: value, .. } = &mut branch else {
            unreachable!()
        };
        *value = "b".repeat(MAX_CHAT_HEADER_REF_BYTES + 1);
        assert!(parse_chat_log_header(&branch, path).is_err());

        let mut worktree = test_created_record(uuid, 1);
        let TranscriptRecord::Created {
            worktree: value, ..
        } = &mut worktree
        else {
            unreachable!()
        };
        *value = PathBuf::from(format!("/{}", "w".repeat(MAX_CHAT_HEADER_PATH_BYTES + 1)));
        assert!(parse_chat_log_header(&worktree, path).is_err());

        let mut oid = test_created_record(uuid, 1);
        let TranscriptRecord::Created {
            base_oid: value, ..
        } = &mut oid
        else {
            unreachable!()
        };
        *value = "g".repeat(40);
        assert!(parse_chat_log_header(&oid, path).is_err());

        let mut repair = test_created_record(uuid, 1);
        let TranscriptRecord::Created { repair: value, .. } = &mut repair else {
            unreachable!()
        };
        *value = Some(Box::new(MutatorRepairBinding {
            operation_id: "r".repeat(MAX_CHAT_HEADER_OPERATION_BYTES + 1),
            base_oid: "a".repeat(40),
            diff_sha256: None,
        }));
        assert!(parse_chat_log_header(&repair, path).is_err());

        let mut incomplete_duplicate = test_created_record(uuid, 1);
        let TranscriptRecord::Created {
            duplicate_request_id,
            ..
        } = &mut incomplete_duplicate
        else {
            unreachable!()
        };
        *duplicate_request_id = Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned());
        assert!(parse_chat_log_header(&incomplete_duplicate, path)
            .unwrap_err()
            .to_string()
            .contains("incomplete duplicate identity"));

        let mut invalid_request = test_created_record(uuid, 1);
        let TranscriptRecord::Created {
            duplicated_from,
            duplicated_messages,
            duplicate_request_id,
            ..
        } = &mut invalid_request
        else {
            unreachable!()
        };
        *duplicated_from = Some("fedcba9876543210fedcba9876543210".to_owned());
        *duplicated_messages = Some(3);
        *duplicate_request_id = Some("NOT-A-CANONICAL-UUID".to_owned());
        assert!(parse_chat_log_header(&invalid_request, path)
            .unwrap_err()
            .to_string()
            .contains("non-canonical duplicate request UUID"));
    }
    #[test]
    fn oversized_unterminated_chat_identity_is_rejected_in_one_bounded_read() {
        let temporary = TempDir::new().unwrap();
        let path = temporary.path().join("broken.jsonl");
        seeddesk_atomic_file::write(&path, vec![b'x'; MAX_CHAT_LOG_HEADER_BYTES]).unwrap();
        let error = open_chat_log(&path).unwrap_err();
        assert!(
            error.to_string().contains("no complete identity"),
            "{error:#}"
        );
    }

    #[test]
    fn a_chat_log_identity_line_reads_every_schema_it_knows_and_no_others() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000005";
        let path = store.log_path(uuid);

        let mut ahead = test_created_record(uuid, 1);
        if let TranscriptRecord::Created { schema, .. } = &mut ahead {
            *schema = CHAT_LOG_SCHEMA + 1;
        }
        seeddesk_atomic_file::write(
            &path,
            format!("{}\n", serde_json::to_string(&ahead).unwrap()),
        )
        .unwrap();
        assert!(open_chat_log(&path)
            .unwrap_err()
            .to_string()
            .contains("schema"));

        fs::remove_file(&path).unwrap();
        let mut retired_field = serde_json::to_value(test_created_record(uuid, 1)).unwrap();
        retired_field.as_object_mut().unwrap().insert(
            "owner_socket".to_owned(),
            Value::String("old.sock".to_owned()),
        );
        seeddesk_atomic_file::write(
            &path,
            format!("{}\n", serde_json::to_string(&retired_field).unwrap()),
        )
        .unwrap();
        assert!(
            open_chat_log(&path).unwrap().is_some(),
            "a retired field must not make a stored chat unreadable"
        );

        for schema in EARLIEST_READABLE_CHAT_LOG_SCHEMA..=CHAT_LOG_SCHEMA {
            fs::remove_file(&path).unwrap();
            let mut known = test_created_record(uuid, 1);
            if let TranscriptRecord::Created { schema: field, .. } = &mut known {
                *field = schema;
            }
            seeddesk_atomic_file::write(
                &path,
                format!("{}\n", serde_json::to_string(&known).unwrap()),
            )
            .unwrap();
            assert!(
                open_chat_log(&path).unwrap().is_some(),
                "schema {schema} is within the readable range and must load"
            );
        }
    }

    #[test]
    fn stored_cursor_chat_headers_and_session_sidecars_remain_readable() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000006";
        let path = store.log_path(uuid);

        let mut legacy = serde_json::to_value(test_created_record(uuid, 1)).unwrap();
        let fields = legacy.as_object_mut().unwrap();
        fields.remove("agent");
        fields.remove("model");
        fields.insert("backend".to_owned(), Value::String("cursor".to_owned()));
        seeddesk_atomic_file::write(
            &path,
            format!("{}\n", serde_json::to_string(&legacy).unwrap()),
        )
        .unwrap();
        let loaded = open_chat_log(&path).unwrap().unwrap();
        assert_eq!(loaded.agent, ChatAgent::chosen(AgentModel::CursorSol));

        let session: AgentSession =
            serde_json::from_str(r#"{"schema":1,"backend":"cursor","id":"cursor-session-42"}"#)
                .unwrap();
        assert_eq!(session.backend, RecordedBackend::RetiredCursor);
        assert_eq!(session.id, "cursor-session-42");
    }
}

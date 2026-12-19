use crate::{AgentModel, MessageDisposition, ProviderDispatchState, Speaker};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Unsent Mutator transcript notice carried along by a later queued message so both reach the agent
/// in one turn (preventing the agent from replying to "new input" before seeing it).
/// Keeps its own item identity so returning the message leaves the notice queued unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CarriedNotice {
    pub item: String,
    pub text: String,
    /// Prepared-chat follow-ups come after the opening, in the same first
    /// prompt, while ordinary continuation notices come before the input.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_message: bool,
    /// What the agent is given for the notice when it differs from `text`;
    /// see [`QueuedMessageRecord::Instruction`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

impl CarriedNotice {
    fn retained_bytes(&self) -> usize {
        self.item
            .len()
            .saturating_add(self.text.len())
            .saturating_add(self.prompt.as_ref().map_or(0, String::len))
    }

    /// The queued notice this was before a message took it along.
    pub fn into_pending(self) -> PendingMessage {
        PendingMessage::Instruction {
            item: self.item,
            text: self.text,
            recorded: !self.after_message,
            prompt: self.prompt,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }
    }
}

fn carried_bytes(carried: &[CarriedNotice]) -> usize {
    carried
        .iter()
        .map(CarriedNotice::retained_bytes)
        .fold(0, usize::saturating_add)
}

fn with_carried_notices<'a>(
    carried: &[CarriedNotice],
    heading: &str,
    message: &'a str,
) -> Cow<'a, str> {
    if carried.is_empty() {
        return Cow::Borrowed(message);
    }
    let mut text = String::new();
    for notice in carried.iter().filter(|notice| !notice.after_message) {
        // A prompt names its own heading after what it puts in front.
        if let Some(prompt) = &notice.prompt {
            text.push_str(prompt.trim_end());
        } else {
            text.push_str("=== The Mutator wrote ===\n");
            text.push_str(notice.text.trim_end());
        }
        text.push_str("\n\n");
    }
    if !heading.is_empty() {
        text.push_str(heading);
        text.push('\n');
    }
    text.push_str(message);
    for notice in carried.iter().filter(|notice| notice.after_message) {
        text.push_str("\n\n=== The Mutator wrote after the opening ===\n");
        text.push_str(notice.text.trim_end());
    }
    Cow::Owned(text)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum QueuedMessageRecord {
    User {
        item: String,
        text: String,
        recorded: bool,
        /// Provider-facing text when it differs from the user's visible
        /// message. A duplicated single-agent chat uses this once to put the
        /// copied conversation in front of its freshly selected model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        /// The Mutator durably crossed the last boundary before provider
        /// dispatch, but did not durably observe acceptance or refusal. No
        /// recovery may replay this operation without an explicit decision.
        #[serde(default, skip_serializing_if = "ProviderDispatchState::is_ready")]
        dispatch_unknown: ProviderDispatchState,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        carried: Vec<CarriedNotice>,
    },
    Instruction {
        item: String,
        text: String,
        recorded: bool,
        /// Provider-facing text when it differs from the transcript.
        /// When resuming a model after a chat stops being mixed, prepends the unseen turns from
        /// other models ahead of the Mutator's words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "ProviderDispatchState::is_ready")]
        dispatch_unknown: ProviderDispatchState,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        carried: Vec<CarriedNotice>,
    },
    Handover {
        item: String,
        text: String,
        model: AgentModel,
        fed: usize,
        #[serde(default, skip_serializing_if = "ProviderDispatchState::is_ready")]
        dispatch_unknown: ProviderDispatchState,
    },
}

impl QueuedMessageRecord {
    pub fn carried(&self) -> &[CarriedNotice] {
        match self {
            Self::User { carried, .. } | Self::Instruction { carried, .. } => carried,
            Self::Handover { .. } => &[],
        }
    }

    /// Every stable identity this entry holds: its own, then those of the
    /// notices it carries, each of which is still one transcript operation.
    pub fn identities(&self) -> impl Iterator<Item = &str> {
        self.item()
            .into_iter()
            .chain(self.carried().iter().map(|notice| notice.item.as_str()))
    }

    pub fn item(&self) -> Option<&str> {
        match self {
            Self::User { item, .. } | Self::Instruction { item, .. } => Some(item),
            Self::Handover { item, .. } => Some(item),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingMessage {
    /// User message that enters the transcript on send and returns to draft if unsent.
    /// When `recorded` is true (e.g. backend refused mid-turn steering and retries next turn), it
    /// must neither be re-recorded nor returned as a draft.
    User {
        item: String,
        text: String,
        recorded: bool,
        prompt: Option<String>,
        dispatch_unknown: ProviderDispatchState,
        carried: Vec<CarriedNotice>,
    },
    /// Mixed-chat conversation handover to one model; already in the transcript, so sending records
    /// nothing and only advances `model`'s feed mark to `fed`.
    /// Carries `model` on the message rather than reading the chat on completion so the mark only
    /// moves for the model actually fed.
    Handover {
        item: String,
        text: String,
        model: AgentModel,
        fed: usize,
        dispatch_unknown: ProviderDispatchState,
    },
    /// Mutator instruction already recorded in the transcript when queued (for immediate UI
    /// visibility), so sending records nothing new.
    /// Unlike `Handover`, it opens no dedicated turn and steers a running turn like a user message
    /// when allowed.
    Instruction {
        item: String,
        text: String,
        recorded: bool,
        prompt: Option<String>,
        dispatch_unknown: ProviderDispatchState,
        carried: Vec<CarriedNotice>,
    },
}

impl PendingMessage {
    #[cfg(any(test, feature = "test-support"))]
    pub fn unsent(text: String) -> Self {
        Self::User {
            item: format!("user:{}", uuid::Uuid::new_v4()),
            text,
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }
    }

    pub fn with_prompt_and_item(text: String, prompt: Option<String>, item: String) -> Self {
        Self::User {
            item,
            text,
            recorded: false,
            prompt,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }
    }

    /// What the agent is given for this message.
    pub fn text(&self) -> Cow<'_, str> {
        match self {
            // A duplicated chat's carry-over prompt already names the user's
            // words as what they now write.
            PendingMessage::User {
                prompt: Some(prompt),
                carried,
                ..
            } => with_carried_notices(carried, "", prompt),
            PendingMessage::User { text, carried, .. } => {
                with_carried_notices(carried, "=== The user now writes ===", text)
            }
            PendingMessage::Instruction {
                prompt: Some(prompt),
                carried,
                ..
            } => with_carried_notices(carried, "", prompt),
            PendingMessage::Instruction { text, carried, .. } => {
                with_carried_notices(carried, "=== The Mutator now writes ===", text)
            }
            PendingMessage::Handover { text, .. } => Cow::Borrowed(text),
        }
    }

    pub(in crate::host::runtime) fn retained_bytes(&self) -> usize {
        match self {
            Self::User {
                text,
                prompt,
                carried,
                ..
            } => text
                .len()
                .saturating_add(prompt.as_ref().map_or(0, String::len))
                .saturating_add(carried_bytes(carried)),
            Self::Instruction {
                text,
                prompt,
                carried,
                ..
            } => text
                .len()
                .saturating_add(prompt.as_ref().map_or(0, String::len))
                .saturating_add(carried_bytes(carried)),
            Self::Handover { text, .. } => text.len(),
        }
    }

    pub(in crate::host::runtime) fn carried(&self) -> &[CarriedNotice] {
        match self {
            Self::User { carried, .. } | Self::Instruction { carried, .. } => carried,
            Self::Handover { .. } => &[],
        }
    }

    /// Take `notices` along, ahead of anything this message already carries.
    pub(in crate::host::runtime) fn carry(&mut self, notices: Vec<CarriedNotice>) {
        if let Self::User { carried, .. } | Self::Instruction { carried, .. } = self {
            let already = std::mem::replace(carried, notices);
            carried.extend(already);
        }
    }

    /// Extracts notices for a subsequent message to carry (existing carried notices first), or
    /// `None` unless this is an unsent `Instruction` already in the transcript.
    pub(in crate::host::runtime) fn into_carried_notices(self) -> Option<Vec<CarriedNotice>> {
        match self {
            Self::Instruction {
                item,
                text,
                recorded: true,
                prompt,
                dispatch_unknown: ProviderDispatchState::Ready,
                mut carried,
            } => {
                carried.push(CarriedNotice {
                    item,
                    text,
                    after_message: false,
                    prompt,
                });
                Some(carried)
            }
            Self::User { .. } | Self::Instruction { .. } | Self::Handover { .. } => None,
        }
    }

    /// What the durable transcript shows for this message. A duplicated
    /// chat's carry-over prompt is transport context, not words the user
    /// wrote, so only the original message is recorded.
    pub(in crate::host::runtime) fn transcript_text(&self) -> &str {
        match self {
            PendingMessage::User { text, .. }
            | PendingMessage::Handover { text, .. }
            | PendingMessage::Instruction { text, .. } => text,
        }
    }

    /// Whether the conversation already carries this message, which is what
    /// keeps it from being written into the transcript — or given back to the
    /// user — a second time.
    pub(in crate::host::runtime) fn recorded(&self) -> bool {
        match self {
            PendingMessage::User { recorded, .. }
            | PendingMessage::Instruction { recorded, .. } => *recorded,
            PendingMessage::Handover { .. } => true,
        }
    }

    pub(in crate::host::runtime) fn transcript_item(&self) -> Option<&str> {
        match self {
            Self::User { item, .. } | Self::Instruction { item, .. } => Some(item),
            Self::Handover { .. } => None,
        }
    }

    /// Which voice the conversation records this message in, and `None` for a
    /// handover, which is made of the conversation and adds nothing to it.
    pub(in crate::host::runtime) fn transcript_speaker(&self) -> Option<Speaker> {
        match self {
            Self::User { .. } => Some(Speaker::User),
            Self::Instruction { .. } => Some(Speaker::Instruction),
            Self::Handover { .. } => None,
        }
    }

    pub fn outbox_id(&self) -> Option<&str> {
        match self {
            Self::User { item, .. } | Self::Instruction { item, .. } => Some(item),
            Self::Handover { item, .. } => Some(item),
        }
    }

    pub fn dispatch_state(&self) -> ProviderDispatchState {
        match self {
            Self::User {
                dispatch_unknown, ..
            }
            | Self::Instruction {
                dispatch_unknown, ..
            }
            | Self::Handover {
                dispatch_unknown, ..
            } => *dispatch_unknown,
        }
    }

    pub fn set_dispatch_state(&mut self, state: ProviderDispatchState) {
        match self {
            Self::User {
                dispatch_unknown, ..
            }
            | Self::Instruction {
                dispatch_unknown, ..
            }
            | Self::Handover {
                dispatch_unknown, ..
            } => *dispatch_unknown = state,
        }
    }

    /// Whether this is the conversation itself, handed to a model that is to
    /// answer it. Such a message opens that model's turn rather than joining
    /// whatever turn happens to be running.
    pub(in crate::host::runtime) fn is_handover(&self) -> bool {
        matches!(self, PendingMessage::Handover { .. })
    }
}

/// Active agent process and in-flight turn state: permanent for single-agent chats, or swapped per
/// model in mixed chats (conversations live in backends).
/// Running one process at a time preserves the invariant that two models never mutate the chat's
/// single worktree concurrently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingDelivery {
    pub id: u64,
    pub(in crate::host::runtime) outbox_id: String,
    pub disposition: MessageDisposition,
    pub(in crate::host::runtime) writer_written: bool,
    pub(in crate::host::runtime) provider_evidence: bool,
    pub(in crate::host::runtime) problem_reported: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn opening_followups_keep_their_order_and_voice_through_the_outbox() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000045";
        let mut message = PendingMessage::with_prompt_and_item(
            "Approved opening".into(),
            None,
            "opening:one".into(),
        );
        message.carry(vec![
            CarriedNotice {
                item: "parent:one".into(),
                text: "First parent message".into(),
                after_message: true,
                prompt: None,
            },
            CarriedNotice {
                item: "parent:two".into(),
                text: "Second parent message".into(),
                after_message: true,
                prompt: None,
            },
        ]);
        let expected = "=== The user now writes ===\nApproved opening\n\n=== The Mutator wrote after the opening ===\nFirst parent message\n\n=== The Mutator wrote after the opening ===\nSecond parent message";
        assert_eq!(message.text(), expected);
        let record = QueuedMessageRecord::User {
            item: "opening:one".into(),
            text: "Approved opening".into(),
            prompt: None,
            recorded: false,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: message.carried().to_vec(),
        };
        store
            .write_chat_queued(identity, std::slice::from_ref(&record))
            .unwrap();
        assert_eq!(store.read_chat_queued(identity).unwrap(), [record]);
    }

    /// Refusal changes only the volatile delivery phase. The original front
    /// entry—with its stable identifier and its place ahead of later work—is
    /// the retry; manufacturing a replacement would create a crash window.
    #[test]
    fn refused_delivery_keeps_the_original_stable_outbox_entry() {
        let pending = VecDeque::from([
            PendingMessage::unsent("first".to_owned()),
            PendingMessage::unsent("second".to_owned()),
        ]);
        let original = pending.front().unwrap().outbox_id().unwrap().to_owned();
        let mut outstanding = BTreeMap::new();
        outstanding.insert(9, "first".to_owned());
        assert_eq!(
            codex_delivery_evidence(
                None,
                &outstanding,
                &json!({"id": 9, "error": {"message": "turn ended"}}),
            ),
            ProviderDeliveryEvidence::SteerRefused
        );
        assert_eq!(
            pending.front().unwrap().outbox_id(),
            Some(original.as_str())
        );
        assert_eq!(
            pending.iter().map(PendingMessage::text).collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    #[test]
    fn durable_outbox_rejects_duplicate_ids_and_empty_provider_prompts() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000043";
        let duplicate = [
            QueuedMessageRecord::User {
                item: "user:same".to_owned(),
                text: "first".to_owned(),
                recorded: false,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            },
            QueuedMessageRecord::Instruction {
                item: "user:same".to_owned(),
                text: "second".to_owned(),
                recorded: false,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            },
        ];
        assert!(store.write_chat_queued(identity, &duplicate).is_err());
        seeddesk_atomic_file::write(
            store.queued_path(identity),
            serde_json::to_vec(&duplicate).unwrap(),
        )
        .unwrap();
        assert!(store.read_chat_queued(identity).is_err());

        let empty_prompt = [QueuedMessageRecord::User {
            item: "user:prompt".to_owned(),
            text: "visible".to_owned(),
            recorded: false,
            prompt: Some(" \n\t ".to_owned()),
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }];
        let empty_instruction_prompt = [QueuedMessageRecord::Instruction {
            item: "gate-wait-resume:prompt".to_owned(),
            text: "visible".to_owned(),
            recorded: true,
            prompt: Some(" \n\t ".to_owned()),
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        }];
        let empty_carried_prompt = [QueuedMessageRecord::User {
            item: "user:carrier".to_owned(),
            text: "visible".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: vec![CarriedNotice {
                item: "gate-wait-resume:carried".to_owned(),
                text: "resumed".to_owned(),
                after_message: false,
                prompt: Some(" \n\t ".to_owned()),
            }],
        }];
        for empty in [
            &empty_prompt[..],
            &empty_instruction_prompt[..],
            &empty_carried_prompt[..],
        ] {
            assert!(store.write_chat_queued(identity, empty).is_err());
            seeddesk_atomic_file::write(
                store.queued_path(identity),
                serde_json::to_vec(empty).unwrap(),
            )
            .unwrap();
            assert!(store.read_chat_queued(identity).is_err());
        }
    }

    /// A continuation whose provider prompt carries a solo model's catch-up
    /// gives the model that prompt, alone or taken along by the person's
    /// message, and keeps it through being given back.
    #[test]
    fn an_instruction_prompt_reaches_the_agent_alone_and_when_carried() {
        let resume = PendingMessage::Instruction {
            item: "landing-wait-resume:one".to_owned(),
            text: "resumed".to_owned(),
            recorded: true,
            prompt: Some("caught up\n\n=== The Mutator now writes ===\nresumed".to_owned()),
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        assert_eq!(
            resume.text(),
            "caught up\n\n=== The Mutator now writes ===\nresumed"
        );
        assert_eq!(resume.transcript_text(), "resumed");

        let carried = resume
            .clone()
            .into_carried_notices()
            .expect("a carried notice");
        let mut message = PendingMessage::unsent("Over to you".to_owned());
        message.carry(carried.clone());
        assert_eq!(
            message.text(),
            "caught up\n\n=== The Mutator now writes ===\nresumed\n\n\
             === The user now writes ===\nOver to you"
        );
        let [notice] = <[CarriedNotice; 1]>::try_from(carried).unwrap();
        assert_eq!(notice.into_pending(), resume);
    }

    #[test]
    fn carried_notices_round_trip_and_are_checked_like_queued_entries() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000044";
        let notice = CarriedNotice {
            after_message: false,
            prompt: Some("caught up, then resumed".to_owned()),
            item: "gate-wait-resume:one".to_owned(),
            text: "resumed".to_owned(),
        };
        let carrier = QueuedMessageRecord::User {
            item: "user:carrier".to_owned(),
            text: "Failed".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: vec![notice.clone()],
        };
        store
            .write_chat_queued(identity, std::slice::from_ref(&carrier))
            .unwrap();
        assert_eq!(
            store.read_chat_queued(identity).unwrap(),
            std::slice::from_ref(&carrier)
        );

        let repeated = [
            carrier.clone(),
            QueuedMessageRecord::Instruction {
                item: notice.item.clone(),
                text: "resumed".to_owned(),
                recorded: true,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            },
        ];
        assert!(store.write_chat_queued(identity, &repeated).is_err());
        seeddesk_atomic_file::write(
            store.queued_path(identity),
            serde_json::to_vec(&repeated).unwrap(),
        )
        .unwrap();
        assert!(store.read_chat_queued(identity).is_err());

        let empty = [QueuedMessageRecord::Instruction {
            item: "instruction:carrier".to_owned(),
            text: "finish the merge".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: vec![CarriedNotice {
                after_message: false,
                prompt: None,
                item: "gate-wait-resume:two".to_owned(),
                text: " \n\t ".to_owned(),
            }],
        }];
        assert!(store.write_chat_queued(identity, &empty).is_err());
        seeddesk_atomic_file::write(
            store.queued_path(identity),
            serde_json::to_vec(&empty).unwrap(),
        )
        .unwrap();
        assert!(store.read_chat_queued(identity).is_err());
    }

    #[test]
    fn mixed_handover_round_trips_through_the_durable_outbox() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000031";
        let handover = QueuedMessageRecord::Handover {
            item: "handover:stable-operation".to_owned(),
            text: "complete bounded conversation context".to_owned(),
            model: AgentModel::CodexSol,
            fed: 91_337,
            dispatch_unknown: ProviderDispatchState::Unknown,
        };
        store
            .write_chat_queued(identity, std::slice::from_ref(&handover))
            .unwrap();
        assert_eq!(store.read_chat_queued(identity).unwrap(), [handover]);
    }

    #[test]
    fn pending_outbox_dispatch_state_tracks_the_current_operation() {
        let mut pending = PendingMessage::with_prompt_and_item(
            "do not duplicate me".to_owned(),
            None,
            "user:stable".to_owned(),
        );
        assert_eq!(pending.dispatch_state(), ProviderDispatchState::Ready);
        pending.set_dispatch_state(ProviderDispatchState::Unknown);
        assert_eq!(pending.dispatch_state(), ProviderDispatchState::Unknown);
        assert_eq!(pending.outbox_id(), Some("user:stable"));
        pending.set_dispatch_state(ProviderDispatchState::Ready);
        assert_eq!(pending.dispatch_state(), ProviderDispatchState::Ready);
    }

    #[test]
    fn durable_dispatch_states_round_trip_without_collapsing_refusals() {
        for state in [
            ProviderDispatchState::Unknown,
            ProviderDispatchState::Refused,
            ProviderDispatchState::RetryAfterTurn,
        ] {
            let record = QueuedMessageRecord::Instruction {
                item: "instruction:state".to_owned(),
                text: "keep me".to_owned(),
                recorded: true,
                prompt: None,
                dispatch_unknown: state,
                carried: Vec::new(),
            };
            let encoded = serde_json::to_vec(&record).unwrap();
            let decoded: QueuedMessageRecord = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(decoded, record);
        }
    }

    #[test]
    fn durable_outbox_rejects_identifier_memory_bypasses() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000032";
        let oversized = QueuedMessageRecord::User {
            item: "i".repeat(MAX_DURABLE_OUTBOX_ITEM_BYTES + 1),
            text: "small body".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        };
        assert!(store.write_chat_queued(identity, &[oversized]).is_err());
        seeddesk_atomic_file::write(
            store.queued_path(identity),
            serde_json::to_vec(&[QueuedMessageRecord::Instruction {
                item: "i".repeat(MAX_DURABLE_OUTBOX_ITEM_BYTES + 1),
                text: "small body".to_owned(),
                recorded: false,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Ready,
                carried: Vec::new(),
            }])
            .unwrap(),
        )
        .unwrap();
        assert!(store.read_chat_queued(identity).is_err());
    }
}

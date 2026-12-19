//! Explicit display provenance. Canonical history and log bodies stay fixed.
use super::{
    chat_identity_in_proposal, manager_event_timestamp, manager_phase_key, proposal_status_key,
};
use crate::short_oid;
use seeddesk_mutator_locale::panels::{format as panel_format, message};
use std::borrow::Cow;

/// The single line a list row shows for an event: its first line that carries
/// anything, since a captured failure arrives as a whole block of text and
/// only its opening line fits a row.
pub fn manager_event_headline(summary: &str) -> &str {
    summary
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
}
use seeddesk_locale::{messages::OwnedMessage, presentation, Preferences};
use seeddesk_workflow::merge_manager_protocol::{
    ActivitySource, ManagerEventKind, ManagerPhase, ManagerSnapshot,
};

pub fn canonical_manager_text<T>(render: impl FnOnce() -> T) -> T {
    presentation::with_preferences(&Preferences::default(), render)
}

fn title_message(key: &'static str, arguments: &[(&str, &str)]) -> OwnedMessage {
    // Only the already bounded title projection retains these arguments. The
    // full event and child log source continue through their original path.
    let bounded: Vec<_> = arguments
        .iter()
        .map(|(name, value)| {
            (
                *name,
                crate::manager::bounded_manager_text(
                    value,
                    crate::manager::MANAGER_ENTRY_TITLE_BYTES,
                ),
            )
        })
        .collect();
    let arguments: Vec<_> = bounded
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    message(key, &arguments)
}

pub fn manager_episode_message(phase: &ManagerPhase) -> OwnedMessage {
    let key = match phase {
        ManagerPhase::Idle | ManagerPhase::InspectingCanonical => "p1396",
        ManagerPhase::Validating { .. } => "p1398",
        _ => manager_phase_key(phase),
    };
    message(key, &[])
}

pub fn manager_activity_episode_message(source: &ActivitySource) -> OwnedMessage {
    message(
        match source {
            ActivitySource::Validation { stage, .. } if stage == "Flake Gate" => {
                "manager.flake_title"
            }
            ActivitySource::Validation { .. } => "p1398",
        },
        &[],
    )
}

pub fn manager_activity_message(source: &ActivitySource) -> OwnedMessage {
    match source {
        ActivitySource::Validation { stage, attempt, .. } => title_message(
            "p1418",
            &[("stage", stage), ("attempt", &attempt.to_string())],
        ),
    }
}

fn paths_message(broker: &[String], acceptance: &[String]) -> OwnedMessage {
    match (broker.len(), acceptance.len()) {
        (0, 0) => message("p1526", &[]),
        (0, 1) => message("p1527", &[]),
        (0, count) => message("p1528", &[("count", &count.to_string())]),
        (1, 0) => message("p1529", &[]),
        (count, 0) => message("p1530", &[("count", &count.to_string())]),
        (broker, acceptance) => message(
            "p1531",
            &[
                ("broker", &broker.to_string()),
                ("acceptance", &acceptance.to_string()),
            ],
        ),
    }
}

pub fn manager_event_title_message(kind: &ManagerEventKind) -> Option<OwnedMessage> {
    use ManagerEventKind as E;
    Some(match kind {
        E::Started => message("p1475", &[]),
        E::Stopped => message("p1476", &[]),
        E::ReconcileRequested { reason } => title_message("p1477", &[("reason", reason)]),
        E::PauseRequested { reason } => title_message("p1478", &[("reason", reason)]),
        E::PhaseChanged { to, .. } => message("p1474", &[])
            .with_message_argument("value0", message(manager_phase_key(to), &[])),
        E::CanonicalObserved { branch, oid, clean } => {
            title_message("p1479", &[("branch", branch), ("value0", short_oid(oid))])
                .with_message_argument(
                    "value1",
                    message(if *clean { "p1447" } else { "p1448" }, &[]),
                )
        }
        E::ProposalSubmitted {
            proposal_id,
            commit_oid,
        } => title_message(
            "p1480",
            &[
                ("proposal_id", proposal_id),
                ("value0", short_oid(commit_oid)),
            ],
        ),
        E::ProposalStatusChanged {
            proposal_id,
            status,
        } => title_message("p1481", &[("proposal_id", proposal_id)])
            .with_message_argument("value0", message(proposal_status_key(status), &[])),
        E::GitOperationStarted { operation_id, .. } => {
            title_message("p1482", &[("operation_id", operation_id)])
        }
        E::GitOperationFinished {
            operation_id,
            resulting_oid,
        } => title_message(
            "p1483",
            &[
                ("operation_id", operation_id),
                ("value0", short_oid(resulting_oid)),
            ],
        ),
        E::UnexpectedRepairDecision {
            operation_id,
            broker_paths,
            acceptance_paths,
            ..
        } => title_message("p1484", &[("operation_id", operation_id)])
            .with_message_argument("value0", paths_message(broker_paths, acceptance_paths)),
        E::RepairDelegated {
            operation_id,
            model,
            attempt,
            notice,
            ..
        } => match notice {
            Some(notice) => title_message(
                "p1485",
                &[
                    ("operation_id", operation_id),
                    ("value0", model.label()),
                    ("notice", notice),
                ],
            ),
            None => title_message(
                "p1486",
                &[
                    ("operation_id", operation_id),
                    ("value0", model.label()),
                    ("attempt", &attempt.to_string()),
                ],
            ),
        },
        E::RepairChatBound { operation_id, .. } => {
            title_message("p1487", &[("operation_id", operation_id)])
        }
        E::RepairChatAttemptEnded {
            operation_id,
            model,
            ..
        } => title_message(
            "p1488",
            &[("operation_id", operation_id), ("value0", model.label())],
        ),
        E::RepairModelEscalated {
            operation_id,
            from,
            to,
            reason,
        } => title_message(
            "p1489",
            &[
                ("operation_id", operation_id),
                ("value0", from.label()),
                ("value1", to.label()),
                ("reason", reason),
            ],
        ),
        E::RepairCapacityUnavailable {
            operation_id,
            retry_not_before_unix_ms,
            reason,
        } => title_message(
            "p1471",
            &[
                ("operation_id", operation_id),
                ("reason", reason),
                (
                    "value0",
                    &manager_event_timestamp(*retry_not_before_unix_ms),
                ),
            ],
        ),
        E::ValidationStarted { oid, attempt, .. } => title_message(
            "p1490",
            &[
                ("value0", short_oid(oid)),
                ("attempt", &attempt.to_string()),
            ],
        ),
        E::ValidationFinished { oid, success, .. } => {
            title_message("p1491", &[("value0", short_oid(oid))]).with_message_argument(
                "value1",
                message(
                    if *success {
                        "manager.status.passed"
                    } else {
                        "p0604"
                    },
                    &[],
                ),
            )
        }
        E::ValidationCancelled { oid, attempt, .. } => title_message(
            "p1492",
            &[
                ("value0", short_oid(oid)),
                ("attempt", &attempt.to_string()),
            ],
        ),
        E::ValidationPrerequisiteUnavailable { oid, reason, .. } => {
            title_message("p1493", &[("value0", short_oid(oid)), ("reason", reason)])
        }
        E::Waiting { reason } => title_message("p1494", &[("reason", reason)]),
        E::Landed { oid } => title_message("p1495", &[("value0", short_oid(oid))]),
        E::PublicationStarted { oid } => title_message("p1496", &[("value0", short_oid(oid))]),
        E::PublicationFinished { oid } => title_message("p1497", &[("value0", short_oid(oid))]),
        E::Blocked { reason, recovery } => {
            title_message("p1498", &[("reason", reason), ("recovery", recovery)])
        }
        E::DependencyApprovalChanged { question } => match question {
            Some(question) => title_message(
                "manager.event.dependency_approval_needed",
                &[("oid", short_oid(&question.commit_oid))],
            ),
            None => title_message("manager.event.dependency_approval_cleared", &[]),
        },
        E::Diagnostic { .. } => return None,
    })
}

pub fn manager_display_title(canonical: &str, source: Option<&OwnedMessage>) -> String {
    match source {
        Some(message) => match message.render(presentation::preferences().language) {
            Ok(text) => crate::manager::bounded_manager_text(
                crate::manager_event_headline(&text),
                crate::manager::MANAGER_ENTRY_TITLE_BYTES,
            ),
            Err(error) => format!("{canonical} ({error})"),
        },
        None => canonical.to_owned(),
    }
}

/// The title a chat's proposal carries when the chat had no name of its own
/// to give it: it names nothing, so the Merge Manager page does not show it.
pub const UNNAMED_PROPOSAL_TITLE: &str = "SeedDesk chat";

/// The most characters of a chat's name the Merge Manager page shows for one
/// proposal, so a long first message does not crowd out what happened to it.
pub const PROPOSAL_NAME_CHARACTERS: usize = 48;

/// Identifies a proposal event (`proposal_id` and optional status key); the display name is
/// resolved at draw time rather than event arrival because snapshots can lag behind events and
/// chats can be renamed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalSubject {
    pub proposal_id: String,
    /// The status the proposal reached, as its locale key, or `None` when the
    /// row records its submission.
    pub status_key: Option<&'static str>,
}

impl ProposalSubject {
    pub fn of(kind: &ManagerEventKind) -> Option<Self> {
        match kind {
            ManagerEventKind::ProposalSubmitted { proposal_id, .. } => Some(Self {
                proposal_id: proposal_id.clone(),
                status_key: None,
            }),
            ManagerEventKind::ProposalStatusChanged {
                proposal_id,
                status,
            } => Some(Self {
                proposal_id: proposal_id.clone(),
                status_key: Some(proposal_status_key(status)),
            }),
            _ => None,
        }
    }

    pub fn retained_bytes(&self) -> usize {
        self.proposal_id.capacity()
    }

    pub fn title(&self, names: &ProposalNames<'_>) -> String {
        let name = names.name(&self.proposal_id);
        let source = match self.status_key {
            Some(status) => message("manager.event.proposal_status", &[("name", &name)])
                .with_message_argument("status", message(status, &[])),
            None => message("manager.event.proposal_submitted", &[("name", &name)]),
        };
        manager_display_title(&name, Some(&source))
    }
}

/// Resolves proposal display names (while opened rows keep the ID): checks current chat title
/// (including archived) so renames appear, falls back to the title recorded at submission, then to
/// the short ID (`Proposal <prefix>`).
pub struct ProposalNames<'a> {
    snapshot: Option<&'a ManagerSnapshot>,
    chat_title: &'a dyn Fn(&str) -> Option<String>,
}

impl<'a> ProposalNames<'a> {
    pub fn new(
        snapshot: Option<&'a ManagerSnapshot>,
        chat_title: &'a dyn Fn(&str) -> Option<String>,
    ) -> Self {
        Self {
            snapshot,
            chat_title,
        }
    }

    pub fn recorded(snapshot: Option<&'a ManagerSnapshot>) -> Self {
        Self::new(snapshot, &no_chat_title)
    }

    pub fn name(&self, proposal_id: &str) -> String {
        match self.chat_name(proposal_id) {
            Some(name) => name,
            None => panel_format(
                "manager.proposal.unnamed",
                &[("number", short_proposal_number(proposal_id))],
            ),
        }
    }

    fn chat_name(&self, proposal_id: &str) -> Option<String> {
        let proposal = self
            .snapshot?
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == proposal_id)?;
        let current = chat_identity_in_proposal(&proposal.chat_id)
            .and_then(|identity| (self.chat_title)(identity))
            .filter(|title| !title.trim().is_empty());
        let name = match current {
            Some(title) => title,
            None => {
                let recorded = proposal.title.trim();
                if recorded.is_empty() || recorded == UNNAMED_PROPOSAL_TITLE {
                    return None;
                }
                recorded.to_owned()
            }
        };
        Some(shortened_proposal_name(&name))
    }

    /// Replaces every proposal ID held by the manager in `line` with its quoted display name.
    pub fn named_in<'line>(&self, line: &'line str) -> Cow<'line, str> {
        let Some(snapshot) = self.snapshot else {
            return Cow::Borrowed(line);
        };
        let mut named = Cow::Borrowed(line);
        for proposal in &snapshot.proposals {
            if proposal.proposal_id.is_empty() || !named.contains(&proposal.proposal_id) {
                continue;
            }
            let name = match self.chat_name(&proposal.proposal_id) {
                Some(name) => panel_format("manager.proposal.quoted", &[("name", &name)]),
                None => short_proposal_number(&proposal.proposal_id).to_owned(),
            };
            named = Cow::Owned(named.replace(&proposal.proposal_id, &name));
        }
        named
    }
}

fn no_chat_title(_identity: &str) -> Option<String> {
    None
}

pub fn short_proposal_number(proposal_id: &str) -> &str {
    let group = proposal_id.split('-').next().unwrap_or(proposal_id);
    if (4..=12).contains(&group.chars().count()) {
        return group;
    }
    match proposal_id.char_indices().nth(8) {
        Some((end, _)) => &proposal_id[..end],
        None => proposal_id,
    }
}

pub fn shortened_proposal_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let name = words.join(" ");
    if name.chars().count() <= PROPOSAL_NAME_CHARACTERS {
        return name;
    }
    let kept: String = name.chars().take(PROPOSAL_NAME_CHARACTERS - 1).collect();
    let cut = match kept.rfind(' ') {
        Some(space) if kept[..space].chars().count() >= PROPOSAL_NAME_CHARACTERS * 2 / 3 => {
            &kept[..space]
        }
        _ => kept.as_str(),
    };
    let cut = cut.trim_end_matches(|character: char| {
        character.is_whitespace() || matches!(character, ',' | ';' | ':' | '.' | '-' | '(')
    });
    format!("{cut}…")
}

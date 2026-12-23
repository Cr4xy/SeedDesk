//! Only a Mutator window subscribes to the merge manager, detects wait rings and lends queue place
//! (`crate::wait_graph`), and reads `crate::done` or stopped-agent state, passing
//! `ManagerLandingRecord` to hosts.
//! `standing` joins those records with chat-store landing markers (which outlive retired manager
//! proposal records) without looping over Git; `until: done` treats resting without marking done as
//! stopped.

use crate::events::mpsc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use seeddesk_workflow::merge_manager_protocol::{
    ManagerSnapshot, ProposalRecord, ProposalStatus, RepairStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::manager::{chat_identity_in_proposal, proposal_merge_still_pending};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::wait_graph::RING_REASON;
use crate::{AgentModel, ChatStore};

pub const TOOL_NAME: &str = "park_until_landed";
/// The most chats one wait names: one multi-launch of `prepare_mutator_chat`
/// prepares at most this many.
pub const MAX_WAITED_CHATS: usize = 16;
/// The longest reason a chat cannot land that a wait keeps. The merge
/// manager's own words can be longer; its view keeps them whole.
pub const MAX_STOP_REASON_BYTES: usize = 160;
/// What the transcript notice of a wait is filed under, followed by its id.
pub const NOTICE_ITEM_PREFIX: &str = "landing-wait:";
/// What a wait's continuation is filed under, followed by its id. One wait
/// has one identity, so however often finishing it is retried after a crash,
/// the outbox holds one continuation.
pub const RESUME_ITEM_PREFIX: &str = "landing-wait-resume:";
/// How the agent reads what a chat it waited for reported. A transcript logs
/// streamed pieces beside progress lines and wakes rather than messages, so
/// the agent is named the one reader that replays it as the Mutator does.
const READING_REPORTS: &str = "Print a chat's final report with `python3 scripts/chat_transcript.py IDENTITY --answers-only --last 1` in SeedDesk, and its whole conversation without those options.";
/// How long the agent's call waits for its host to answer: a window has to
/// read the merge manager's records for the named chats first, which it does
/// on its next look at this chat.
const PARK_ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
const PARK_ANSWER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.landing_park_answer");
/// The most park requests waiting for the chat host at once. One agent makes
/// one call at a time.
const MAX_PENDING_PARKS: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeOn {
    #[default]
    All,
    Any,
}

impl WakeOn {
    /// Default waits keep the old record shape for older hosts.
    pub fn is_all(&self) -> bool {
        *self == Self::All
    }
}

pub fn parse_wake_on(arguments: &Value) -> Result<WakeOn> {
    arguments.get("wake_on").map_or(Ok(WakeOn::All), |mode| {
        serde_json::from_value(mode.clone()).context("wake_on must be all or any")
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Until {
    /// Its work has landed on canonical, or, for a child, reached its parent.
    #[default]
    Landed,
    /// Its task is finished with nothing of it left to land: its done mark
    /// is filled (`crate::done`). A chat that lands parts of its work on the
    /// way is waited for to the end.
    Done,
}

impl Until {
    /// Default waits keep the old record shape for older hosts.
    pub fn is_landed(&self) -> bool {
        *self == Self::Landed
    }
}

pub fn parse_until(arguments: &Value) -> Result<Until> {
    arguments.get("until").map_or(Ok(Until::Landed), |until| {
        serde_json::from_value(until.clone()).context("until must be landed or done")
    })
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "chats": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_WAITED_CHATS,
                "items": {
                    "type": "string",
                    "pattern": "^[0-9a-f]{32}$",
                    "minLength": 32,
                    "maxLength": 32
                }
            },
            "wake_on": {
                "type": "string",
                "enum": ["all", "any"],
                "default": "all"
            },
            "until": {
                "type": "string",
                "enum": ["landed", "done"],
                "default": "landed"
            }
        },
        "required": ["chats"],
        "additionalProperties": false
    })
}

pub fn parse_chats(arguments: &Value) -> Result<Vec<String>> {
    ensure!(
        arguments
            .as_object()
            .is_some_and(|object| object.contains_key("chats")
                && object
                    .keys()
                    .all(|key| matches!(key.as_str(), "chats" | "wake_on" | "until"))),
        "{TOOL_NAME} accepts only chats, wake_on and until"
    );
    parse_wake_on(arguments)?;
    parse_until(arguments)?;
    let listed = arguments["chats"]
        .as_array()
        .context("chats must be a list of chat identities")?;
    let mut chats = Vec::new();
    for chat in listed {
        let chat = chat
            .as_str()
            .context("each chat must be an exact 32-character chat identity")?;
        ensure!(
            crate::is_chat_identity(chat),
            "{chat:?} is not an exact 32-character chat identity; copy it from the chat's chat: link or its transcript's file name"
        );
        if !chats.iter().any(|known| known == chat) {
            chats.push(chat.to_owned());
        }
    }
    validate_chat_list(&chats)?;
    Ok(chats)
}

fn validate_chat_list(chats: &[String]) -> Result<()> {
    ensure!(!chats.is_empty(), "name at least one chat to wait for");
    ensure!(
        chats.len() <= MAX_WAITED_CHATS,
        "a wait names at most {MAX_WAITED_CHATS} chats"
    );
    for (index, chat) in chats.iter().enumerate() {
        crate::validate_chat_identity(chat)?;
        ensure!(
            !chats[..index].contains(chat),
            "a wait names each chat once"
        );
    }
    Ok(())
}

/// The merge manager's half of a chat's standing as read by a subscribing window.
/// Existence, archived state, and landing markers from retired manager proposals belong to the chat
/// store, which the waiting host reads itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerLandingRecord {
    pub chat: String,
    /// The exact submission this report answers, for a chat waiting on itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<Submission>,
    /// The canonical commit the newest landed proposal of this chat that the
    /// manager still reports landed as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_oid: Option<String>,
    /// An approved proposal of this chat is still on its way: queued,
    /// integrating, handed back for a conflict, under repair, or integrated
    /// and waiting to land.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    /// The asset repository commits that landed with that proposal: where the
    /// chat's work in asset repositories is now, on each clone's branch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub landed_repositories: Vec<LandedRepository>,
    /// The chat's done mark is filled: its task is finished with nothing of
    /// it left to land (`crate::done`). A window says so only to a host
    /// waiting until done, which is the only one that reads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandedRepository {
    pub name: String,
    pub commit: String,
}

/// The accepted source commits a chat waits to land. App-only submissions
/// share a SeedDesk commit, so the repository commits are part of the identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub commit: String,
    pub repositories: Vec<LandedRepository>,
}

impl Submission {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            is_commit(&self.commit),
            "a submission names one full commit"
        );
        validate_landed_repositories(&self.repositories)
    }
}

fn validate_landed_repositories(landed: &[LandedRepository]) -> Result<()> {
    ensure!(
        landed.len() <= seeddesk_asset_repositories::configuration::MAX_REPOSITORIES,
        "a landing names at most as many asset repositories as a person may configure"
    );
    for (index, repository) in landed.iter().enumerate() {
        ensure!(
            seeddesk_asset_repositories::RepositoryName::parse(&repository.name).is_ok()
                && is_commit(&repository.commit)
                && landed[..index]
                    .iter()
                    .all(|earlier| earlier.name != repository.name),
            "a landing names each asset repository once, with one full commit"
        );
    }
    Ok(())
}

impl ManagerLandingRecord {
    pub fn validate(&self) -> Result<()> {
        crate::validate_chat_identity(&self.chat)?;
        if let Some(submission) = &self.submission {
            submission.validate()?;
        }
        ensure!(
            self.landed_oid.as_deref().is_none_or(is_commit),
            "a landing names one full commit"
        );
        ensure!(
            self.stopped
                .as_deref()
                .is_none_or(|reason| reason_text(reason) == reason && !reason.is_empty()),
            "a reason a chat cannot land is one bounded line"
        );
        validate_landed_repositories(&self.landed_repositories)
    }
}

fn is_commit(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn reason_text(reason: &str) -> String {
    let line = crate::collapse_control_runs(reason, false)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if line.len() <= MAX_STOP_REASON_BYTES {
        return line;
    }
    let mut end = MAX_STOP_REASON_BYTES - '…'.len_utf8();
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

/// Snapshot view of `identity`: proposals in conflict-handback or automatic manager repair count as
/// in flight because Mutator starts the resolving agent without user action.
/// Repairs awaiting the person's approval or decision, or a blocked newest proposal with nothing
/// else in flight, report as stopped.
pub fn manager_landing_record(snapshot: &ManagerSnapshot, identity: &str) -> ManagerLandingRecord {
    manager_record(snapshot, identity, None)
}

fn manager_record(
    snapshot: &ManagerSnapshot,
    identity: &str,
    submission: Option<&Submission>,
) -> ManagerLandingRecord {
    let mut proposals: Vec<&ProposalRecord> = snapshot
        .proposals
        .iter()
        .filter(|proposal| chat_identity_in_proposal(&proposal.chat_id) == Some(identity))
        .filter(|proposal| {
            submission.is_none_or(|submission| {
                proposal.commit_oid == submission.commit
                    && proposal.repositories.len() == submission.repositories.len()
                    && submission.repositories.iter().all(|repository| {
                        proposal.repositories.iter().any(|part| {
                            part.name == repository.name && part.commit_oid == repository.commit
                        })
                    })
            })
        })
        .collect();
    proposals.sort_by_key(|proposal| proposal.submitted_unix_ms);
    let pending = proposals
        .iter()
        .any(|proposal| proposal_merge_still_pending(&proposal.status));
    let waits_for_a_person = proposals.iter().find_map(|proposal| match &proposal.status {
        ProposalStatus::AwaitingRepairApproval { .. } => Some(
            "the Merge Manager repaired its proposal, and that repair is waiting for the person to approve it",
        ),
        ProposalStatus::AwaitingConflictRepair { operation_id }
            if snapshot.repairs.iter().any(|repair| {
                repair.operation_id == *operation_id
                    && repair.status == RepairStatus::AwaitingDecision
            }) =>
        {
            Some("a repair of its proposal is waiting for the person's decision in the Merge Manager")
        }
        ProposalStatus::Integrated { .. }
            if snapshot
                .dependency_approval
                .as_ref()
                .is_some_and(|question| question.holding)
                || matches!(
                    snapshot.phase,
                    seeddesk_workflow::merge_manager_protocol::ManagerPhase::RepairingInChat {
                        operation: seeddesk_workflow::merge_manager_protocol::GitOperationKind::DeclinedDependencyLanding,
                        ..
                    }
                ) =>
        {
            Some("the Merge Manager is waiting for the person to approve or decline dependencies before landing")
        }
        _ => None,
    });
    let newest_settled = proposals.iter().rev().find(|proposal| {
        matches!(
            proposal.status,
            ProposalStatus::Landed { .. } | ProposalStatus::Blocked { .. }
        ) || (submission.is_some() && matches!(proposal.status, ProposalStatus::Withdrawn))
    });
    let blocked = match newest_settled.map(|proposal| &proposal.status) {
        Some(ProposalStatus::Withdrawn) if submission.is_some() && !pending => {
            Some("the submission was withdrawn from the Merge Manager".to_owned())
        }
        Some(ProposalStatus::Blocked { reason }) if !pending => Some(reason_text(&format!(
            "the Merge Manager stopped its proposal: {reason}"
        ))),
        _ => None,
    };
    // A proposal lands its asset repository commits before SeedDesk's, so a
    // landed proposal's repositories are on their clones' branches.
    let landed = proposals
        .iter()
        .rev()
        .find_map(|proposal| match &proposal.status {
            ProposalStatus::Landed { canonical_oid } if is_commit(canonical_oid) => {
                Some((canonical_oid.clone(), &proposal.repositories))
            }
            _ => None,
        })
        // A blocked newest proposal says the chat's latest work is not the
        // work that landed, so an older landing is not reported beside it.
        .filter(|_| blocked.is_none());
    ManagerLandingRecord {
        chat: identity.to_owned(),
        submission: submission.cloned(),
        landed_oid: landed.as_ref().map(|(oid, _)| oid.clone()),
        pending,
        done: false,
        stopped: waits_for_a_person.map(str::to_owned).or(blocked),
        landed_repositories: landed
            .map(|(_, repositories)| {
                repositories
                    .iter()
                    .map(|part| LandedRepository {
                        name: part.name.clone(),
                        commit: part.commit_oid.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Echo submission identity so delayed general reports cannot end a newly admitted wait.
pub fn manager_submission_record(
    snapshot: &ManagerSnapshot,
    identity: &str,
    submission: &Submission,
) -> ManagerLandingRecord {
    manager_record(snapshot, identity, Some(submission))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredChatFacts {
    /// The chat's transcript exists and the chat is not being deleted.
    pub present: bool,
    pub archived: bool,
    /// The canonical commit its newest landing was recorded as.
    pub merged: Option<String>,
    /// The commit a chat a coordinator started reported to it.
    pub reported: Option<String>,
    pub reviewed: bool,
    /// Its coordinator found that reported commit in its own branch.
    pub integrated: bool,
}

impl StoredChatFacts {
    pub fn read(store: &ChatStore, identity: &str) -> Self {
        let present = std::fs::symlink_metadata(store.log_path(identity))
            .is_ok_and(|metadata| metadata.is_file())
            && !store.read_chat_deleting(identity);
        let archived = present && store.read_chat_archived(identity);
        let report = store.read_child_report(identity).ok().flatten();
        let setting = store.read_child_setting(identity).ok().flatten();
        let integrated = report.as_ref().is_some_and(|report| {
            setting
                .as_ref()
                .is_some_and(|setting| report.is_integrated(setting))
        });
        // An already-acknowledged child report does not satisfy a new wait; the coordinator waits
        // for the next report.
        // Only a child archived after integration has nothing more to come and stands integrated.
        let acknowledged = report.as_ref().is_some_and(|report| {
            setting
                .as_ref()
                .is_some_and(|setting| setting.acknowledged == Some(report.reported_unix_ms))
        });
        let reviewed = report
            .as_ref()
            .is_some_and(|report| report.is_findings_only() && (!acknowledged || archived));
        let reported = report
            .filter(|_| !acknowledged || (archived && integrated))
            .and_then(|report| report.commit);
        Self {
            present,
            archived,
            merged: store.read_chat_merged(identity),
            integrated: integrated && reported.is_some(),
            reported,
            reviewed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Waiting,
    Landed(String),
    Stopped(String),
    /// A chat a coordinator started reported this commit of its work to
    /// it. A child lands nothing on canonical itself: reporting is how its
    /// work arrives where it goes.
    Reported(String),
    /// A completed review offers no commit for merging.
    Reviewed,
    /// Its coordinator found that reported commit in its own branch.
    Integrated(String),
    /// Its task is finished with nothing of it left to land, which a wait
    /// until done waits for; its newest landing, when one is known.
    Done(Option<String>),
}

impl Standing {
    /// The one final-standing test for both modes. A child's report counts
    /// as its landing, so a coordinator waits for children exactly as any
    /// chat waits for others.
    pub fn final_wake(&self) -> Option<LandingWake> {
        match self {
            Self::Waiting => None,
            Self::Landed(_)
            | Self::Reported(_)
            | Self::Reviewed
            | Self::Integrated(_)
            | Self::Done(_) => Some(LandingWake::Landed),
            Self::Stopped(_) => Some(LandingWake::Stopped),
        }
    }

    fn reported(&self) -> bool {
        matches!(
            self,
            Self::Reported(_) | Self::Reviewed | Self::Integrated(_)
        )
    }
}

/// Joins chat-store facts and `ManagerLandingRecord`: in-flight proposals keep `until: landed`
/// alive even if archived unless a repair awaits the person.
/// `until: done` counts a chat only once its done mark is set, regardless of prior landings, and
/// stops if archived or deleted first.
pub fn standing(
    stored: &StoredChatFacts,
    manager: &ManagerLandingRecord,
    until: Until,
) -> Standing {
    // A child's report comes first: a child whose agent rests after
    // reporting has not stopped with nothing on its way, and one archived
    // once its work was integrated delivered it all the same.
    if stored.reviewed {
        return Standing::Reviewed;
    }
    if let Some(commit) = &stored.reported {
        return if stored.integrated {
            Standing::Integrated(commit.clone())
        } else {
            Standing::Reported(commit.clone())
        };
    }
    if let Some(reason) = &manager.stopped {
        return Standing::Stopped(reason.clone());
    }
    if until == Until::Done {
        return if manager.done {
            Standing::Done(manager.landed_oid.clone().or_else(|| stored.merged.clone()))
        } else if !stored.present {
            Standing::Stopped("it was deleted before it was done".to_owned())
        } else if stored.archived {
            Standing::Stopped("it was archived before it was done".to_owned())
        } else {
            Standing::Waiting
        };
    }
    if manager.pending {
        return Standing::Waiting;
    }
    if let Some(oid) = manager.landed_oid.as_ref().or(stored.merged.as_ref()) {
        return Standing::Landed(oid.clone());
    }
    if !stored.present {
        return Standing::Stopped("it was deleted before its work landed".to_owned());
    }
    if stored.archived {
        return Standing::Stopped("it was archived before its work landed".to_owned());
    }
    Standing::Waiting
}

/// How the reason a window gives for a chat whose agent stopped with nothing
/// of its work on its way to land begins, so a host can tell it from every
/// other reason a chat cannot land and say what to do.
pub const AGENT_STOPPED_REASON: &str = "its agent stopped";

/// The whole reason a window gives a wait until done for a chat whose agent
/// came to rest with nothing on its way and without marking itself done. It
/// begins as every agent's stop does.
pub const AGENT_NOT_DONE_REASON: &str = "its agent stopped without marking its task done";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftBehind {
    Nothing,
    Uncommitted,
    /// Commits, but none its gate accepted.
    Unaccepted,
}

pub fn agent_stopped_reason(left: LeftBehind) -> String {
    let what = match left {
        LeftBehind::Nothing => "without committing anything",
        LeftBehind::Uncommitted => "with uncommitted changes and no commit its gate accepted",
        LeftBehind::Unaccepted => "without a commit its gate accepted",
    };
    format!("{AGENT_STOPPED_REASON} {what}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitedChat {
    pub chat: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<Submission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub landed_repositories: Vec<LandedRepository>,
    /// The commit a chat a coordinator started reported to it. Written only
    /// for such a chat, so every other wait reads as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviewed: bool,
    /// Its coordinator found that commit in its own branch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub integrated: bool,
    /// Its task is finished with nothing of it left to land, which only a
    /// wait until done records; `landed` beside it is its newest landing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

impl WaitedChat {
    pub fn waiting(chat: &str) -> Self {
        Self {
            chat: chat.to_owned(),
            submission: None,
            landed: None,
            stopped: None,
            landed_repositories: Vec::new(),
            reported: None,
            reviewed: false,
            integrated: false,
            done: false,
        }
    }

    pub fn from_record(chat: &str, standing: &Standing, record: &ManagerLandingRecord) -> Self {
        let mut waited = Self::with_standing(chat, standing);
        if waited.landed.is_some() {
            waited.landed_repositories = record.landed_repositories.clone();
        }
        waited
    }

    fn landing_text(&self, canonical: &str) -> String {
        let mut text = format!("landed on canonical in {canonical}");
        for repository in &self.landed_repositories {
            text.push_str(&format!(
                ", and in the asset repository {} in {}",
                repository.name, repository.commit
            ));
        }
        text
    }

    pub fn standing(&self) -> Standing {
        if self.reviewed {
            return Standing::Reviewed;
        }
        if self.done {
            return Standing::Done(self.landed.clone());
        }
        match (&self.landed, &self.stopped, &self.reported) {
            (Some(oid), _, _) => Standing::Landed(oid.clone()),
            (None, Some(reason), _) => Standing::Stopped(reason.clone()),
            (None, None, Some(commit)) if self.integrated => Standing::Integrated(commit.clone()),
            (None, None, Some(commit)) => Standing::Reported(commit.clone()),
            (None, None, None) => Standing::Waiting,
        }
    }

    pub fn with_standing(chat: &str, standing: &Standing) -> Self {
        let mut waited = Self::waiting(chat);
        match standing {
            Standing::Waiting => {}
            Standing::Reviewed => waited.reviewed = true,
            Standing::Landed(oid) => waited.landed = Some(oid.clone()),
            Standing::Stopped(reason) => waited.stopped = Some(reason.clone()),
            Standing::Reported(commit) => waited.reported = Some(commit.clone()),
            Standing::Integrated(commit) => {
                waited.reported = Some(commit.clone());
                waited.integrated = true;
            }
            Standing::Done(landed) => {
                waited.landed.clone_from(landed);
                waited.done = true;
            }
        }
        waited
    }

    fn arrived(&self) -> bool {
        self.landed.is_some() || self.reported.is_some() || self.reviewed || self.done
    }

    fn done_text(&self) -> String {
        match &self.landed {
            Some(canonical) => format!("is done, and its work {}", self.landing_text(canonical)),
            None => "is done".to_owned(),
        }
    }

    fn report_text(commit: &str, integrated: bool) -> String {
        if integrated {
            format!("reported its work as commit {commit}, which is in its parent's branch now")
        } else {
            format!("reported its work as commit {commit} for its parent to merge")
        }
    }

    fn validate(&self) -> Result<()> {
        crate::validate_chat_identity(&self.chat)?;
        if let Some(submission) = &self.submission {
            submission.validate()?;
            ensure!(
                !self.done && !self.reviewed && self.reported.is_none(),
                "a submission wait carries only canonical landing state"
            );
        }
        ensure!(
            !self.reviewed
                || (self.reported.is_none()
                    && self.landed.is_none()
                    && self.stopped.is_none()
                    && !self.integrated
                    && !self.done),
            "a completed review carries no merge or landing state"
        );
        ensure!(
            self.landed.as_deref().is_none_or(is_commit),
            "a landing names one full commit"
        );
        ensure!(
            self.landed.is_none() || self.stopped.is_none(),
            "a chat either landed or cannot land"
        );
        ensure!(
            self.landed.is_some() || self.landed_repositories.is_empty(),
            "only a landing names asset repository commits"
        );
        ensure!(
            self.reported.as_deref().is_none_or(is_commit),
            "a report names one full commit"
        );
        ensure!(
            self.reported.is_none() || (self.landed.is_none() && self.stopped.is_none()),
            "a child either reported or landed or cannot land"
        );
        ensure!(
            self.reported.is_some() || !self.integrated,
            "only a report is integrated"
        );
        ensure!(
            !self.done || (self.stopped.is_none() && self.reported.is_none()),
            "a chat either is done or cannot land or reported"
        );
        validate_landed_repositories(&self.landed_repositories)?;
        ensure!(
            self.stopped
                .as_deref()
                .is_none_or(|reason| reason_text(reason) == reason && !reason.is_empty()),
            "a reason a chat cannot land is one bounded line"
        );
        Ok(())
    }
}

/// The wait a chat's host reports in its snapshot: the chats its agent asked
/// to wait for, and how each stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingWaitWire {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub children: bool,
    /// A message from the recorded parent, independent of its landing state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coordinator: bool,
    /// Whether the agent is parked on these chats, rather than still in the
    /// call that asked, which is waiting for a window to report on them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parked: bool,
    #[serde(default, skip_serializing_if = "WakeOn::is_all")]
    pub wake_on: WakeOn,
    #[serde(default, skip_serializing_if = "Until::is_landed")]
    pub until: Until,
    pub chats: Vec<WaitedChat>,
}

impl LandingWaitWire {
    pub fn submission(&self) -> Option<&Submission> {
        self.chats.first().and_then(|chat| chat.submission.as_ref())
    }
    /// This report as a window may use it: nothing a host could not have
    /// sent is drawn or answered.
    pub fn bounded(self) -> Option<Self> {
        let chats: Vec<String> = self.chats.iter().map(|chat| chat.chat.clone()).collect();
        if self.chats.iter().any(|chat| chat.submission.is_some())
            && (self.chats.len() != 1
                || self.children
                || self.coordinator
                || self.until != Until::Landed)
        {
            return None;
        }
        ((if self.coordinator {
            !self.children
                && chats.len() == 1
                && self.wake_on == WakeOn::All
                && self.until == Until::Landed
                && validate_chat_list(&chats).is_ok()
                && self
                    .chats
                    .iter()
                    .all(|chat| matches!(chat.standing(), Standing::Waiting | Standing::Stopped(_)))
        } else if self.children {
            chats.iter().all(|chat| crate::is_chat_identity(chat))
                && chats
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == chats.len()
        } else {
            validate_chat_list(&chats).is_ok()
        }) && self.chats.iter().all(|chat| chat.validate().is_ok()))
        .then_some(self)
    }

    /// How many of its chats have landed, a child's report counting as its
    /// landing and, for a wait until done, being done as arriving.
    pub fn landed(&self) -> usize {
        self.chats.iter().filter(|chat| chat.arrived()).count()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingWake {
    Landed,
    Stopped,
    Person,
    Mutator,
}

/// Persisted before reaping provider; removed only after continuation is durably queued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableLandingWait {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub children: bool,
    /// A message from the recorded parent, independent of its landing state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coordinator: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_change: Option<crate::children_wait::ChildChange>,
    /// Further changes of other children that were ready with `child_change`, handed in the same
    /// wake. A single change leaves this out, as a record from before it existed does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_changes: Vec<crate::children_wait::ChildChange>,
    pub id: String,
    pub model: AgentModel,
    #[serde(default, skip_serializing_if = "WakeOn::is_all")]
    pub wake_on: WakeOn,
    #[serde(default, skip_serializing_if = "Until::is_landed")]
    pub until: Until,
    pub chats: Vec<WaitedChat>,
    /// Set before delivery so a restarted host preserves the same ending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub woke: Option<LandingWake>,
    /// A SeedDesk restart happened while the chat waited, which the
    /// continuation says rather than a message of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restarted: bool,
}

impl DurableLandingWait {
    /// Every child change this wake hands over, each of a different child.
    pub fn all_child_changes(&self) -> impl Iterator<Item = &crate::children_wait::ChildChange> {
        self.child_change.iter().chain(&self.child_changes)
    }

    pub fn set_child_changes(&mut self, changes: Vec<crate::children_wait::ChildChange>) {
        let mut changes = changes.into_iter();
        self.child_change = changes.next();
        self.child_changes = changes.collect();
    }

    pub fn submission(&self) -> Option<&Submission> {
        self.chats.first().and_then(|chat| chat.submission.as_ref())
    }

    pub fn validate(&self) -> Result<()> {
        crate::validate_chat_identity(&self.id)?;
        let chats: Vec<String> = self.chats.iter().map(|chat| chat.chat.clone()).collect();
        if self.chats.iter().any(|chat| chat.submission.is_some()) {
            ensure!(
                self.chats.len() == 1
                    && !self.children
                    && !self.coordinator
                    && self.until == Until::Landed,
                "a submission wait names only its own chat and waits for a landing"
            );
        }
        if self.coordinator {
            ensure!(
                !self.children
                    && self.chats.len() == 1
                    && self.wake_on == WakeOn::All
                    && self.until == Until::Landed
                    && self.child_change.is_none(),
                "a coordinator message wait names only its parent"
            );
            ensure!(
                self.chats.iter().all(|chat| matches!(
                    chat.standing(),
                    Standing::Waiting | Standing::Stopped(_)
                )),
                "a coordinator message wait carries no landing state"
            );
        }
        if self.children {
            ensure!(
                self.chats.is_empty(),
                "a child wait follows the current children"
            );
            ensure!(
                self.child_change.is_some() || self.child_changes.is_empty(),
                "further child changes follow a first one"
            );
            let mut changed = std::collections::BTreeSet::new();
            for change in self.all_child_changes() {
                change.validate()?;
                ensure!(
                    changed.insert(change.chat()),
                    "a child wait hands over one change of each child"
                );
            }
            ensure!(
                changed.len() <= crate::children_wait::MAX_CHILD_CHANGES_PER_WAKE,
                "a child wait hands over a bounded number of changes"
            );
        } else {
            ensure!(
                self.child_change.is_none() && self.child_changes.is_empty(),
                "only a child wait carries a child change"
            );
            validate_chat_list(&chats)?;
        }
        for chat in &self.chats {
            chat.validate()?;
        }
        Ok(())
    }

    /// How many of its chats have landed, a child's report counting as its
    /// landing and, for a wait until done, being done as arriving.
    pub fn landed(&self) -> usize {
        self.chats.iter().filter(|chat| chat.arrived()).count()
    }

    /// The final chat responsible for this ending. Input order breaks a
    /// tie within a report; the persisted report keeps the choice stable.
    fn ending_chat(&self) -> Option<&WaitedChat> {
        let wake = self.woke.or_else(|| self.settled());
        self.chats
            .iter()
            .find(|chat| wake.is_some() && chat.standing().final_wake() == wake)
    }

    pub fn settled(&self) -> Option<LandingWake> {
        if self.coordinator {
            return self
                .chats
                .iter()
                .any(|chat| chat.stopped.is_some())
                .then_some(LandingWake::Stopped);
        }
        let finals = || self.chats.iter().map(|chat| chat.standing().final_wake());
        match self.wake_on {
            WakeOn::Any => finals().flatten().next(),
            WakeOn::All if finals().any(|wake| wake == Some(LandingWake::Stopped)) => {
                Some(LandingWake::Stopped)
            }
            WakeOn::All if finals().all(|wake| wake.is_some()) => Some(LandingWake::Landed),
            WakeOn::All => None,
        }
    }
}

const RING_WAKE: &str = "The chats you waited for wait, directly or through other chats, for your own work to land, so no chat in that ring could ever have been resumed: Mutator woke every chat in it. Settle with them who goes first: take what you need from another chat's branch instead of waiting for it to land, or finish and gate your own work so it can land, and tell the person when only they can decide. A wait that closes a ring again is woken again.";

const AGENT_STOPPED_WAKE: &str = "A chat you waited for finished its turn with nothing on its way to land, so its work cannot land until someone writes to it: Mutator resumed you before the others landed. Read its final report, and tell the person when only they can get its work moving again.";

const AGENT_NOT_DONE_WAKE: &str = "A chat you waited for finished its turn without marking its task done and with nothing on its way to land, so it will not be done until someone writes to it: Mutator resumed you before the others were done. Read its final report, and tell the person when only they can get it moving again.";

/// Whether a chat this wait named stopped it for a reason that begins with
/// `prefix`, which is how a window names a ring or an agent that stopped.
fn woken_for(wait: &DurableLandingWait, prefix: &str) -> bool {
    wait.ending_chat().is_some_and(|chat| {
        chat.stopped
            .as_deref()
            .is_some_and(|reason| reason.starts_with(prefix))
    })
}

pub fn transcript_path(store: &ChatStore, chat: &str) -> String {
    store.log_path(chat).display().to_string()
}

fn standing_lines(
    chats: &[WaitedChat],
    until: Until,
    transcripts: &impl Fn(&str) -> String,
) -> String {
    chats
        .iter()
        .map(|chat| {
            let standing = match chat.standing() {
                Standing::Landed(oid) => chat.landing_text(&oid),
                Standing::Stopped(reason) if until == Until::Done => {
                    format!("is not done: {reason}")
                }
                Standing::Stopped(reason) => format!("has not landed: {reason}"),
                Standing::Waiting if until == Until::Done => "is not done yet".to_owned(),
                Standing::Waiting => "has not landed yet".to_owned(),
                Standing::Reviewed => {
                    "completed a review; nothing is offered for merging".to_owned()
                }
                Standing::Reported(commit) => WaitedChat::report_text(&commit, false),
                Standing::Integrated(commit) => WaitedChat::report_text(&commit, true),
                Standing::Done(_) => chat.done_text(),
            };
            format!(
                "- [chat {id}](chat:{id}) {standing}. Transcript: {}",
                transcripts(&chat.chat),
                id = chat.chat,
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the agent is handed when its wait ends. It is derived from the saved
/// record and the chat store's fixed location alone, so finishing the same
/// wait again after a crash queues exactly the same text.
pub fn continuation(wait: &DurableLandingWait, transcripts: &impl Fn(&str) -> String) -> String {
    if let Some(submission) = wait.submission() {
        let outcome = match wait.woke {
            Some(LandingWake::Landed) => "The accepted submission landed on canonical.",
            Some(LandingWake::Stopped) => "The accepted submission cannot land without action.",
            Some(LandingWake::Mutator) => {
                "Mutator sent new input, ending the wait before landing was confirmed."
            }
            _ => "The person sent new input, ending the wait before landing was confirmed.",
        };
        return format!("Mutator resumed this conversation from its wait for its own submission to land.\n{}Submission: {}.\n{outcome}\n{}\nThe wait has ended. Landing does not mean the change is running; use park_until_restarted if the next step needs a restart. Waiting accepted nothing, and every gate and acceptance rule still applies.",
            if wait.restarted { "SeedDesk was restarted while you were waiting.\n" } else { "" },
            submission.commit, standing_lines(&wait.chats, wait.until, transcripts));
    }
    let restart = if wait.restarted {
        "SeedDesk was restarted while you were waiting for other chats to land.\n"
    } else {
        ""
    };
    let ended_by_report = wait
        .ending_chat()
        .is_some_and(|chat| chat.standing().reported());
    let done = wait.until == Until::Done;
    let cause = match wait.woke {
        Some(LandingWake::Landed) if wait.wake_on == WakeOn::Any && ended_by_report => {
            "The first chat you waited for reported its work to you.".to_owned()
        }
        Some(LandingWake::Landed) if done && wait.wake_on == WakeOn::Any => {
            "The first chat you waited for is done.".to_owned()
        }
        Some(LandingWake::Landed) if done && wait.chats.iter().any(|chat| chat.reported.is_some() || chat.reviewed) => {
            "Every chat you waited for is done or reported its work to you.".to_owned()
        }
        Some(LandingWake::Landed) if done => "Every chat you waited for is done.".to_owned(),
        Some(LandingWake::Landed) if wait.wake_on == WakeOn::Any => {
            "The first chat you waited for has landed on canonical.".to_owned()
        }
        Some(LandingWake::Landed) if wait.chats.iter().any(|chat| chat.reported.is_some() || chat.reviewed) => {
            "Every chat you waited for has landed on canonical or reported its work to you."
                .to_owned()
        }
        Some(LandingWake::Landed) => {
            "Every chat you waited for has landed on canonical.".to_owned()
        }
        Some(LandingWake::Stopped) if woken_for(wait, RING_REASON) => RING_WAKE.to_owned(),
        Some(LandingWake::Stopped) if woken_for(wait, AGENT_NOT_DONE_REASON) => {
            AGENT_NOT_DONE_WAKE.to_owned()
        }
        Some(LandingWake::Stopped) if woken_for(wait, AGENT_STOPPED_REASON) => {
            AGENT_STOPPED_WAKE.to_owned()
        }
        Some(LandingWake::Stopped) if done => "A chat you waited for can no longer be done without someone acting, so Mutator resumed you before the others were done.".to_owned(),
        Some(LandingWake::Stopped) => "A chat you waited for can no longer land without someone acting, so Mutator resumed you before the others landed.".to_owned(),
        Some(LandingWake::Person) | None => format!(
            "The person sent new input, which ended the wait. {} of {} chats had {}.",
            wait.landed(),
            wait.chats.len(),
            if done { "finished" } else { "landed" }
        ),
        Some(LandingWake::Mutator) => format!(
            "The Mutator wrote to you, which ended the wait. {} of {} chats had {}.",
            wait.landed(),
            wait.chats.len(),
            if done { "finished" } else { "landed" }
        ),
    };
    let ended_by = ending_chat_text(wait);
    format!(
        "Mutator resumed this conversation from its wait for other chats to {}.\n{restart}{cause}{ended_by}\n{}\n{READING_REPORTS} The wait has ended; call {TOOL_NAME} again to wait once more. Waiting accepted nothing, and every gate and acceptance rule still applies to this chat's own work.",
        if done { "be done" } else { "land" },
        standing_lines(&wait.chats, wait.until, transcripts)
    )
}

fn ending_chat_text(wait: &DurableLandingWait) -> String {
    let wake = wait.woke.or_else(|| wait.settled());
    if wait.wake_on == WakeOn::All && wake != Some(LandingWake::Stopped) {
        return String::new();
    }
    wait.ending_chat().map_or_else(String::new, |chat| {
        let why = match chat.standing() {
            Standing::Landed(oid) => chat.landing_text(&oid),
            Standing::Stopped(reason) => reason,
            Standing::Reviewed => "completed a review; nothing is offered for merging".to_owned(),
            Standing::Reported(commit) => WaitedChat::report_text(&commit, false),
            Standing::Integrated(commit) => WaitedChat::report_text(&commit, true),
            Standing::Done(_) => chat.done_text(),
            Standing::Waiting => unreachable!("only final chats end a wait"),
        };
        format!(
            "\nThe wait ended for [chat {id}](chat:{id}): {why}.",
            id = chat.chat
        )
    })
}

pub fn notice(wait: &DurableLandingWait, names: &impl Fn(&str) -> Option<String>) -> String {
    if let Some(submission) = wait.submission() {
        return format!("Agent parked until its accepted submission {} lands on canonical. Manual merge and Auto merge remain available. Write to this chat to end the wait early.", submission.commit);
    }
    let lines = wait
        .chats
        .iter()
        .map(|chat| {
            let label = names(&chat.chat)
                .map(|name| name.replace(['[', ']'], ""))
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| format!("chat {}", &chat.chat[..8]));
            let done = wait.until == Until::Done;
            let standing = match chat.standing() {
                Standing::Landed(oid) => format!("landed in {}", &oid[..oid.len().min(10)]),
                Standing::Stopped(reason) if done => format!("cannot be done: {reason}"),
                Standing::Stopped(reason) => format!("cannot land: {reason}"),
                Standing::Waiting if done => "not done yet".to_owned(),
                Standing::Waiting => "not landed yet".to_owned(),
                Standing::Reviewed => "review completed; nothing to merge".to_owned(),
                Standing::Reported(commit) => {
                    format!("reported {}", &commit[..commit.len().min(10)])
                }
                Standing::Integrated(commit) => {
                    format!("reported {}, merged", &commit[..commit.len().min(10)])
                }
                Standing::Done(_) => "done".to_owned(),
            };
            format!("- [{label}](chat:{}) · {standing}", chat.chat)
        })
        .collect::<Vec<_>>()
        .join("\n");
    if wait.until == Until::Done {
        return if wait.wake_on == WakeOn::Any {
            format!(
                "Agent parked until the first of {} chats is done or cannot be done without someone acting. Write to this chat to end the wait early.\n{lines}",
                wait.chats.len()
            )
        } else {
            format!(
                "Agent parked until {} done: {} of {} so far. Write to this chat to end the wait early.\n{lines}",
                if wait.chats.len() == 1 {
                    "another chat is".to_owned()
                } else {
                    format!("{} other chats are", wait.chats.len())
                },
                wait.landed(),
                wait.chats.len()
            )
        };
    }
    if wait.wake_on == WakeOn::Any {
        return format!(
            "Agent parked until the first of {} chats lands or cannot land without someone acting. Write to this chat to end the wait early.\n{lines}",
            wait.chats.len()
        );
    }
    format!(
        "Agent parked until {} landed: {} of {} so far. Write to this chat to end the wait early.\n{lines}",
        if wait.chats.len() == 1 {
            "another chat's work has".to_owned()
        } else {
            format!("{} other chats' work has", wait.chats.len())
        },
        wait.landed(),
        wait.chats.len()
    )
}

#[derive(Debug)]
pub struct LandingParkRequest {
    pub children: bool,
    pub coordinator: bool,
    pub wake_on: WakeOn,
    pub until: Until,
    pub chats: Vec<String>,
    pub reply: mpsc::SyncSender<VmPortalReply>,
}

impl LandingParkRequest {
    pub fn refused(&self, reason: impl AsRef<str>) -> VmPortalReply {
        let mut reply = refused(reason.as_ref());
        if self.coordinator {
            reply.data["tool"] = json!(crate::coordinator_tools::COORDINATOR_WAIT_TOOL);
        } else if self.children {
            reply.data["tool"] = json!(crate::coordinator_tools::CHILDREN_WAIT_TOOL);
        }
        reply
    }
}

/// The queue between a chat's tool portal, which takes a park request, and
/// its host, which owns the provider the request parks.
#[derive(Debug)]
pub struct LandingParks {
    sender: mpsc::SyncSender<LandingParkRequest>,
    pending: Mutex<mpsc::Receiver<LandingParkRequest>>,
}

impl Default for LandingParks {
    fn default() -> Self {
        let (sender, pending) = mpsc::sync_channel(MAX_PENDING_PARKS);
        Self {
            sender,
            pending: Mutex::new(pending),
        }
    }
}

impl LandingParks {
    pub fn submit(
        &self,
        chats: &[String],
        wake_on: WakeOn,
        until: Until,
    ) -> Result<mpsc::Receiver<VmPortalReply>> {
        validate_chat_list(chats)?;
        let (reply, answer) = mpsc::sync_channel(1);
        self.sender
            .try_send(LandingParkRequest {
                coordinator: false,
                children: false,
                chats: chats.to_vec(),
                wake_on,
                until,
                reply,
            })
            .ok()
            .context("this chat is already handing a wait to Mutator")?;
        Ok(answer)
    }

    pub fn park_news(&self, coordinator: bool) -> VmPortalReply {
        let tool = if coordinator {
            crate::coordinator_tools::COORDINATOR_WAIT_TOOL
        } else {
            crate::coordinator_tools::CHILDREN_WAIT_TOOL
        };
        let (reply, answer) = mpsc::sync_channel(1);
        if self
            .sender
            .try_send(LandingParkRequest {
                coordinator,
                children: !coordinator,
                chats: Vec::new(),
                wake_on: if coordinator {
                    WakeOn::All
                } else {
                    WakeOn::Any
                },
                until: Until::Landed,
                reply,
            })
            .is_err()
        {
            let mut reply = refused("This chat is already handing a wait to Mutator.");
            reply.data["tool"] = json!(tool);
            return reply;
        }
        self.await_answer(answer, tool)
    }

    /// Asks the chat host to park on `chats` and waits until the wait is saved (so the agent ends
    /// its turn and the host reaps its provider), the host refuses, or the wait settles before
    /// parking.
    pub fn park(&self, chats: &[String], wake_on: WakeOn, until: Until) -> VmPortalReply {
        let answer = match self.submit(chats, wake_on, until) {
            Ok(answer) => answer,
            Err(error) => {
                return VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    format!("Nothing was parked: {error:#}"),
                    json!({"tool": TOOL_NAME, "parked": false}),
                )
            }
        };
        self.await_answer(answer, TOOL_NAME)
    }

    fn await_answer(&self, answer: mpsc::Receiver<VmPortalReply>, tool: &str) -> VmPortalReply {
        let deadline = PARK_ANSWER.deadline(crate::host_pressure::dilated(PARK_ANSWER_TIMEOUT));
        let answered = loop {
            match answer.recv_timeout(PARK_ANSWER.remaining(deadline)) {
                // The wait's own timeout only ends it early; the watchdog decides.
                Err(mpsc::RecvTimeoutError::Timeout) if !PARK_ANSWER.expired(deadline) => {}
                answered => break answered,
            }
        };
        answered.unwrap_or_else(|_| {
            VmPortalReply::new(
                VmPortalOutcome::Unavailable,
                format!("Mutator has not confirmed the wait. Whether this chat is parked is not known; if you are still running, call {tool} again."),
                json!({"tool": tool, "parked": Value::Null}),
            )
        })
    }

    pub fn take(&self) -> Option<LandingParkRequest> {
        self.pending.lock().ok()?.try_recv().ok()
    }
}

pub fn settled_reply(
    wait: &DurableLandingWait,
    transcripts: &impl Fn(&str) -> String,
) -> VmPortalReply {
    if let Some(submission) = wait.submission() {
        return VmPortalReply::new(VmPortalOutcome::Ok,
            format!("Nothing was parked: this chat's accepted submission {} {}.\n{}\nWaiting accepted nothing.",
                submission.commit,
                if wait.settled() == Some(LandingWake::Landed) { "already landed on canonical" } else { "cannot land without action" },
                standing_lines(&wait.chats, wait.until, transcripts)),
            json!({"tool": TOOL_NAME, "parked": false, "submission": submission, "chats": waited_chats_data(&wait.chats, transcripts)}));
    }
    let summary = if wait.until == Until::Done {
        match (wait.wake_on, wait.settled()) {
            (WakeOn::Any, _) => "Nothing was parked: a chat you named is already done or cannot be done without someone acting.",
            (WakeOn::All, Some(LandingWake::Landed)) => "Nothing was parked: every chat you named is already done.",
            (WakeOn::All, _) => "Nothing was parked: a chat you named can no longer be done without someone acting.",
        }
    } else if wait.wake_on == WakeOn::Any && wait.chats.iter().any(|chat| chat.reviewed) {
        "Nothing was parked: a child completed a review; nothing is offered for merging."
    } else if wait.wake_on == WakeOn::Any {
        "Nothing was parked: a chat you named already landed or cannot land without someone acting."
    } else if wait.settled() == Some(LandingWake::Landed)
        && wait
            .chats
            .iter()
            .any(|chat| chat.reported.is_some() || chat.reviewed)
    {
        "Nothing was parked: every chat you named has already landed on canonical or reported its \
         work to you."
    } else if wait.settled() == Some(LandingWake::Landed) {
        "Nothing was parked: every chat you named has already landed on canonical."
    } else {
        "Nothing was parked: a chat you named can no longer land without someone acting."
    };
    VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "{summary}{}\n{}\n{READING_REPORTS} Waiting accepted nothing.",
            ending_chat_text(wait),
            standing_lines(&wait.chats, wait.until, transcripts)
        ),
        json!({
            "tool": TOOL_NAME,
            "parked": false,
            "wake_on": wait.wake_on,
            "until": wait.until,
            "chats": waited_chats_data(&wait.chats, transcripts),
        }),
    )
}

pub fn waited_chats_data(chats: &[WaitedChat], transcripts: &impl Fn(&str) -> String) -> Value {
    Value::Array(
        chats
            .iter()
            .map(|chat| {
                json!({
                    "chat": chat.chat,
                    "landed_in": chat.landed,
                    "cannot_land": chat.stopped,
                    "reported": chat.reported,
                    "review_completed": chat.reviewed,
                    "integrated": chat.integrated,
                    "done": chat.done,
                    "transcript": transcripts(&chat.chat),
                })
            })
            .collect(),
    )
}

pub fn refused(reason: impl std::fmt::Display) -> VmPortalReply {
    VmPortalReply::new(
        VmPortalOutcome::Refused,
        format!("Nothing was parked. {reason}"),
        json!({"tool": TOOL_NAME, "parked": false}),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_transcripts(directory: &std::path::Path) -> impl Fn(&str) -> String + '_ {
    move |chat| {
        directory
            .join(format!("{chat}.jsonl"))
            .display()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{test_manager_snapshot, test_proposal};
    use seeddesk_workflow::merge_manager_protocol::{
        GitOperationKind, ManagerPhase, RepairBackend, RepairModel, RepairRecord,
    };

    const FIRST: &str = "0123456789abcdef0123456789abcdef";
    const SECOND: &str = "fedcba9876543210fedcba9876543210";

    fn proposal(
        chat: &str,
        id: &str,
        submitted_unix_ms: u64,
        status: ProposalStatus,
    ) -> ProposalRecord {
        let mut proposal = test_proposal(&format!("mutator/{chat}/chat-7"), status);
        proposal.proposal_id = id.to_owned();
        proposal.submitted_unix_ms = submitted_unix_ms;
        proposal
    }

    fn landed(oid: char) -> ProposalStatus {
        ProposalStatus::Landed {
            canonical_oid: oid.to_string().repeat(40),
        }
    }

    fn repair(operation_id: &str, status: RepairStatus) -> RepairRecord {
        RepairRecord {
            repositories: Vec::new(),
            operation_id: operation_id.to_owned(),
            operation: GitOperationKind::ValidationFailure,
            proposal_id: Some("p-2".to_owned()),
            backend: RepairBackend::Claude.into(),
            model: RepairModel::ClaudeOpus,
            exhausted_terminal_models: Vec::new(),
            unknown_usage_terminal_failures: Vec::new(),
            clean_validation_retry: false,
            returned_results: 0,
            failure: None,
            before_oid: "a".repeat(40),
            target_oid: "b".repeat(40),
            resulting_oid: None,
            status,
            attempt: 1,
            created_unix_ms: 1,
            repair_chat: None,
            instruction_id: None,
            notice: None,
        }
    }

    fn snapshot(proposals: Vec<ProposalRecord>) -> ManagerSnapshot {
        let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
        snapshot.proposals = proposals;
        snapshot
    }

    fn present() -> StoredChatFacts {
        StoredChatFacts {
            present: true,
            archived: false,
            merged: None,
            reported: None,
            reviewed: false,
            integrated: false,
        }
    }

    #[test]
    fn exact_submission_reports_ignore_previous_parts_and_distinguish_app_heads() {
        let submission = Submission {
            commit: "c".repeat(40),
            repositories: vec![LandedRepository {
                name: "example".to_owned(),
                commit: "a".repeat(40),
            }],
        };
        let mut exact = proposal(FIRST, "current", 2, landed('e'));
        exact.commit_oid = submission.commit.clone();
        exact.repositories = vec![
            seeddesk_workflow::merge_manager_protocol::ProposalRepository {
                name: "example".to_owned(),
                worktree: "/example".into(),
                base_oid: Some("b".repeat(40)),
                commit_oid: "a".repeat(40),
            },
        ];
        let mut earlier = exact.clone();
        earlier.proposal_id = "earlier".to_owned();
        earlier.submitted_unix_ms = 1;
        earlier.repositories[0].commit_oid = "b".repeat(40);
        let old = snapshot(vec![earlier.clone()]);
        assert_eq!(
            manager_submission_record(&old, FIRST, &submission).landed_oid,
            None
        );
        let record =
            manager_submission_record(&snapshot(vec![earlier, exact.clone()]), FIRST, &submission);
        assert_eq!(record.landed_oid, Some("e".repeat(40)));
        assert_eq!(record.submission.as_ref(), Some(&submission));
        for status in [
            ProposalStatus::Withdrawn,
            ProposalStatus::Blocked {
                reason: "rejected".to_owned(),
            },
        ] {
            exact.status = status;
            let record =
                manager_submission_record(&snapshot(vec![exact.clone()]), FIRST, &submission);
            assert!(record.stopped.is_some());
            assert!(record.landed_oid.is_none());
        }
    }

    #[test]
    fn a_call_names_exact_identities_each_once_and_nothing_else() {
        assert_eq!(
            parse_chats(&json!({"chats": [FIRST, SECOND, FIRST]})).unwrap(),
            vec![FIRST.to_owned(), SECOND.to_owned()]
        );
        for refused in [
            json!({}),
            json!({"chats": []}),
            json!({"chats": FIRST}),
            json!({"chats": ["chat-7"]}),
            json!({"chats": [FIRST.to_uppercase()]}),
            json!({"chats": [FIRST], "until": "merged"}),
            json!({"chats": [FIRST], "until": true}),
            json!({"chats": [FIRST], "attempt_id": "a"}),
            json!({"chats": [FIRST], "wake_on": "either"}),
            json!({"chats": [FIRST], "wake_on": null}),
            json!({"chats": [FIRST], "wake_on": true}),
            json!({"chats": (0..=MAX_WAITED_CHATS).map(|n| format!("{n:032x}")).collect::<Vec<_>>()}),
        ] {
            assert!(parse_chats(&refused).is_err(), "{refused}");
        }
    }

    /// Guards that `until: done` ignores prior landings until the done mark is set, while `until:
    /// landed` keeps its existing wire and record shape.
    #[test]
    fn a_wait_until_done_counts_a_chat_only_once_it_is_done() {
        let arguments = json!({"chats": [FIRST], "until": "done"});
        assert_eq!(parse_chats(&arguments).unwrap(), [FIRST]);
        assert_eq!(parse_until(&arguments).unwrap(), Until::Done);
        assert_eq!(
            parse_until(&json!({"chats": [FIRST]})).unwrap(),
            Until::Landed
        );
        let mut record = ManagerLandingRecord {
            submission: None,
            chat: FIRST.to_owned(),
            landed_oid: Some("a".repeat(40)),
            pending: false,
            done: false,
            stopped: None,
            landed_repositories: Vec::new(),
        };
        assert_eq!(
            standing(&present(), &record, Until::Landed),
            Standing::Landed("a".repeat(40))
        );
        assert_eq!(
            standing(&present(), &record, Until::Done),
            Standing::Waiting,
            "a landing alone is not done"
        );
        record.done = true;
        assert_eq!(
            standing(&present(), &record, Until::Done),
            Standing::Done(Some("a".repeat(40)))
        );
        record.landed_oid = None;
        assert_eq!(
            standing(&present(), &record, Until::Done),
            Standing::Done(None),
            "a chat with nothing to land is done without a landing"
        );
        record.done = false;
        let archived = StoredChatFacts {
            archived: true,
            ..present()
        };
        assert!(matches!(
            standing(&archived, &record, Until::Done),
            Standing::Stopped(reason) if reason.contains("before it was done")
        ));
        record.stopped = Some(AGENT_NOT_DONE_REASON.to_owned());
        assert_eq!(
            standing(&present(), &record, Until::Done),
            Standing::Stopped(AGENT_NOT_DONE_REASON.to_owned())
        );

        let done = WaitedChat::from_record(
            FIRST,
            &Standing::Done(Some("a".repeat(40))),
            &ManagerLandingRecord {
                stopped: None,
                done: true,
                landed_oid: Some("a".repeat(40)),
                ..record.clone()
            },
        );
        done.validate().unwrap();
        assert_eq!(done.standing(), Standing::Done(Some("a".repeat(40))));
        let mut wait = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: WakeOn::All,
            until: Until::Done,
            chats: vec![done, WaitedChat::waiting(SECOND)],
            woke: None,
            restarted: false,
        };
        wait.validate().unwrap();
        assert_eq!(wait.settled(), None, "the second chat is not done yet");
        assert_eq!(wait.landed(), 1);
        wait.chats[1] = WaitedChat::with_standing(SECOND, &Standing::Done(None));
        assert_eq!(wait.settled(), Some(LandingWake::Landed));
        wait.woke = wait.settled();
        let text = continuation(&wait, &|chat| format!("{chat}.jsonl"));
        assert!(
            text.contains("Every chat you waited for is done."),
            "{text}"
        );
        assert!(
            text.contains("is done, and its work landed on canonical in"),
            "{text}"
        );
        let stored = serde_json::to_value(&wait).unwrap();
        assert_eq!(stored["until"], "done");
        let reread: DurableLandingWait = serde_json::from_value(stored).unwrap();
        assert_eq!(reread, wait);

        let stopped = DurableLandingWait {
            chats: vec![WaitedChat::with_standing(
                FIRST,
                &Standing::Stopped(AGENT_NOT_DONE_REASON.to_owned()),
            )],
            woke: Some(LandingWake::Stopped),
            ..wait.clone()
        };
        let text = continuation(&stopped, &|chat| format!("{chat}.jsonl"));
        assert!(
            text.contains("without marking its task done"),
            "the agent that never marked itself done is named as such: {text}"
        );
        assert!(text.contains("is not done: its agent stopped"), "{text}");

        let landed = DurableLandingWait {
            until: Until::Landed,
            ..wait
        };
        assert!(
            serde_json::to_value(&landed)
                .unwrap()
                .get("until")
                .is_none(),
            "a wait for a landing keeps the shape older hosts read"
        );
        let wire = LandingWaitWire {
            coordinator: false,
            children: false,
            parked: true,
            wake_on: WakeOn::All,
            until: Until::Done,
            chats: vec![WaitedChat::waiting(FIRST)],
        };
        assert_eq!(
            crate::localization::landing_wait_status(&wire),
            "Waiting for another chat to be done"
        );
        assert!(
            serde_json::to_value(&ManagerLandingRecord {
                done: false,
                ..record
            })
            .unwrap()
            .get("done")
            .is_none(),
            "a record names done only when it is"
        );
    }

    #[test]
    fn the_mode_defaults_to_all_and_only_accepts_all_or_any() {
        assert_eq!(
            parse_wake_on(&json!({"chats": [FIRST]})).unwrap(),
            WakeOn::All
        );
        for mode in [WakeOn::All, WakeOn::Any] {
            let arguments = json!({"chats": [FIRST], "wake_on": mode});
            assert_eq!(parse_chats(&arguments).unwrap(), [FIRST]);
            assert_eq!(parse_wake_on(&arguments).unwrap(), mode);
        }
    }

    #[test]
    fn both_modes_use_the_same_final_standings() {
        let mut wait = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: WakeOn::Any,
            until: crate::landing_wait::Until::Landed,
            chats: vec![WaitedChat::waiting(FIRST), WaitedChat::waiting(SECOND)],
            woke: None,
            restarted: false,
        };
        assert_eq!(wait.settled(), None);
        for (standing, wake) in [
            (Standing::Landed("d".repeat(40)), LandingWake::Landed),
            (
                Standing::Stopped("it was archived".to_owned()),
                LandingWake::Stopped,
            ),
        ] {
            wait.chats[1] = WaitedChat::with_standing(SECOND, &standing);
            wait.wake_on = WakeOn::Any;
            assert_eq!(wait.settled(), Some(wake));
            wait.wake_on = WakeOn::All;
            assert_eq!(
                wait.settled(),
                (wake == LandingWake::Stopped).then_some(wake)
            );
            wait.chats[0] = WaitedChat::with_standing(FIRST, &Standing::Landed("e".repeat(40)));
            assert_eq!(wait.settled(), Some(wake));
            wait.chats[0] = WaitedChat::waiting(FIRST);
        }
    }

    #[test]
    fn legacy_saved_waits_and_wire_reports_default_to_all() {
        let document = json!({
            "id": "a".repeat(32), "model": AgentModel::ClaudeOpus,
            "chats": [WaitedChat::waiting(FIRST)]
        });
        let mut wait: DurableLandingWait = serde_json::from_value(document.clone()).unwrap();
        assert_eq!(wait.wake_on, WakeOn::All);
        assert_eq!(serde_json::to_value(&wait).unwrap(), document);
        wait.wake_on = WakeOn::Any;
        let any = serde_json::to_value(&wait).unwrap();
        assert_eq!(any["wake_on"], "any");
        assert_eq!(
            serde_json::from_value::<DurableLandingWait>(any).unwrap(),
            wait
        );
        let wire: LandingWaitWire =
            serde_json::from_value(json!({"parked": true, "chats": wait.chats})).unwrap();
        assert_eq!(wire.wake_on, WakeOn::All);
        assert!(serde_json::to_value(wire).unwrap().get("wake_on").is_none());
    }

    /// Guards that a coordinator child's report (or branch-integrated report) ends the wait even
    /// when `stopped` is set, because a child never lands on canonical on its own.
    #[test]
    fn a_childs_report_ends_a_wait_though_its_agent_rests() {
        let mut record = manager_landing_record(&snapshot(Vec::new()), FIRST);
        record.stopped = Some(reason_text(
            "its agent stopped with nothing on its way to land",
        ));
        let commit = "c".repeat(40);
        let mut facts = present();
        assert!(matches!(
            standing(&facts, &record, crate::landing_wait::Until::Landed),
            Standing::Stopped(_)
        ));
        facts.reported = Some(commit.clone());
        let reported = standing(&facts, &record, crate::landing_wait::Until::Landed);
        assert_eq!(reported, Standing::Reported(commit.clone()));
        assert_eq!(reported.final_wake(), Some(LandingWake::Landed));
        facts.integrated = true;
        let integrated = standing(&facts, &record, crate::landing_wait::Until::Landed);
        assert_eq!(integrated, Standing::Integrated(commit.clone()));
        assert_eq!(integrated.final_wake(), Some(LandingWake::Landed));

        let waited = WaitedChat::from_record(FIRST, &integrated, &record);
        waited.validate().unwrap();
        assert_eq!(waited.standing(), integrated);
        let read: WaitedChat =
            serde_json::from_value(serde_json::to_value(&waited).unwrap()).unwrap();
        assert_eq!(read, waited);
        let wait = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: WakeOn::Any,
            until: crate::landing_wait::Until::Landed,
            chats: vec![waited, WaitedChat::waiting(SECOND)],
            woke: None,
            restarted: false,
        };
        assert_eq!(wait.settled(), Some(LandingWake::Landed));
        assert_eq!(wait.landed(), 1);
    }

    #[test]
    fn landed_work_with_nothing_newer_on_its_way_counts_as_landed() {
        let record = manager_landing_record(
            &snapshot(vec![proposal(FIRST, "p-1", 1, landed('d'))]),
            FIRST,
        );
        assert_eq!(record.landed_oid.as_deref(), Some("d".repeat(40).as_str()));
        assert!(!record.pending && record.stopped.is_none());
        assert_eq!(
            standing(&present(), &record, crate::landing_wait::Until::Landed),
            Standing::Landed("d".repeat(40))
        );
        assert_eq!(
            manager_landing_record(
                &snapshot(vec![proposal(FIRST, "p-1", 1, landed('d'))]),
                SECOND
            ),
            ManagerLandingRecord {
                submission: None,
                chat: SECOND.to_owned(),
                landed_oid: None,
                pending: false,
                done: false,
                stopped: None,
                landed_repositories: Vec::new(),
            }
        );
    }

    #[test]
    fn landed_asset_repository_work_is_named_with_the_landing() {
        let mut app_work = proposal(FIRST, "p-1", 1, landed('d'));
        app_work.repositories = vec![
            seeddesk_workflow::merge_manager_protocol::ProposalRepository {
                name: "our-apps".to_owned(),
                worktree: std::path::PathBuf::from("/workspace/our-apps"),
                base_oid: None,
                commit_oid: "1".repeat(40),
            },
        ];
        let record = manager_landing_record(&snapshot(vec![app_work.clone()]), FIRST);
        let named = vec![LandedRepository {
            name: "our-apps".to_owned(),
            commit: "1".repeat(40),
        }];
        assert_eq!(record.landed_repositories, named);
        record.validate().unwrap();
        let waited = WaitedChat::from_record(
            FIRST,
            &standing(&present(), &record, crate::landing_wait::Until::Landed),
            &record,
        );
        assert_eq!(waited.landed_repositories, named);
        let wait = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: vec![waited],
            woke: Some(LandingWake::Landed),
            restarted: false,
        };
        wait.validate().unwrap();
        let text = continuation(&wait, &test_transcripts(std::path::Path::new("/chats")));
        assert!(
            text.contains(&format!(
                "landed on canonical in {}, and in the asset repository our-apps in {}.",
                "d".repeat(40),
                "1".repeat(40)
            )),
            "{text}"
        );

        // Work of it still on its way names no landing at all.
        let travelling = manager_landing_record(
            &snapshot(vec![
                app_work,
                proposal(FIRST, "p-2", 2, ProposalStatus::Queued),
            ]),
            FIRST,
        );
        let waiting = WaitedChat::from_record(
            FIRST,
            &standing(&present(), &travelling, crate::landing_wait::Until::Landed),
            &travelling,
        );
        assert_eq!(waiting.landed, None);
        assert!(waiting.landed_repositories.is_empty());
    }

    #[test]
    fn newer_approved_work_still_on_its_way_keeps_the_wait_going() {
        for travelling in [
            ProposalStatus::Queued,
            ProposalStatus::Integrating,
            ProposalStatus::Integrated {
                integration_oid: "e".repeat(40),
            },
            // Handed back to the chat, whose agent Mutator starts to resolve
            // it: still on its way without anyone pressing anything.
            ProposalStatus::Conflict {
                repositories: Vec::new(),
                operation_id: "op".to_owned(),
                integration_oid: "e".repeat(40),
                notice: None,
            },
            ProposalStatus::AwaitingConflictRepair {
                operation_id: "repair-1".to_owned(),
            },
        ] {
            let record = manager_landing_record(
                &snapshot(vec![
                    proposal(FIRST, "p-1", 1, landed('d')),
                    proposal(FIRST, "p-2", 2, travelling.clone()),
                ]),
                FIRST,
            );
            assert!(record.pending, "{travelling:?}");
            assert_eq!(
                standing(&present(), &record, crate::landing_wait::Until::Landed),
                Standing::Waiting,
                "{travelling:?}"
            );
        }
    }

    #[test]
    fn a_repair_waiting_for_the_person_stops_the_wait() {
        let approval = manager_landing_record(
            &snapshot(vec![proposal(
                FIRST,
                "p-2",
                2,
                ProposalStatus::AwaitingRepairApproval {
                    operation_id: "repair-1".to_owned(),
                    repaired_oid: "e".repeat(40),
                },
            )]),
            FIRST,
        );
        assert!(approval.pending);
        assert!(
            matches!(standing(&present(), &approval, crate::landing_wait::Until::Landed), Standing::Stopped(reason) if reason.contains("approve"))
        );

        let mut decision = snapshot(vec![proposal(
            FIRST,
            "p-2",
            2,
            ProposalStatus::AwaitingConflictRepair {
                operation_id: "repair-1".to_owned(),
            },
        )]);
        decision.repairs = vec![repair("repair-1", RepairStatus::AwaitingEdits)];
        assert_eq!(
            standing(
                &present(),
                &manager_landing_record(&decision, FIRST),
                crate::landing_wait::Until::Landed
            ),
            Standing::Waiting,
            "a repair chat still working is on its way"
        );
        decision.repairs = vec![repair("repair-1", RepairStatus::AwaitingDecision)];
        assert!(matches!(
            standing(&present(), &manager_landing_record(&decision, FIRST), crate::landing_wait::Until::Landed),
            Standing::Stopped(reason) if reason.contains("decision")
        ));
    }

    #[test]
    fn a_blocked_newest_proposal_stops_the_wait_and_an_older_one_does_not() {
        let blocked = ProposalStatus::Blocked {
            reason: "the range touches a forbidden path\nsecond line".to_owned(),
        };
        let record = manager_landing_record(
            &snapshot(vec![
                proposal(FIRST, "p-1", 1, landed('d')),
                proposal(FIRST, "p-2", 2, blocked.clone()),
            ]),
            FIRST,
        );
        assert_eq!(record.landed_oid, None);
        let reason = record.stopped.clone().unwrap();
        assert!(
            reason.starts_with("the Merge Manager stopped its proposal: the range touches"),
            "{reason}"
        );
        assert!(!reason.contains('\n'));
        // Even beside a landing the chat store remembers.
        let merged = StoredChatFacts {
            merged: Some("d".repeat(40)),
            ..present()
        };
        assert!(matches!(
            standing(&merged, &record, crate::landing_wait::Until::Landed),
            Standing::Stopped(_)
        ));

        let older = manager_landing_record(
            &snapshot(vec![
                proposal(FIRST, "p-1", 1, blocked.clone()),
                proposal(FIRST, "p-2", 2, landed('d')),
            ]),
            FIRST,
        );
        assert_eq!(
            standing(&present(), &older, crate::landing_wait::Until::Landed),
            Standing::Landed("d".repeat(40))
        );

        let again = manager_landing_record(
            &snapshot(vec![
                proposal(FIRST, "p-1", 1, blocked),
                proposal(FIRST, "p-2", 2, ProposalStatus::Queued),
            ]),
            FIRST,
        );
        assert_eq!(
            standing(&present(), &again, crate::landing_wait::Until::Landed),
            Standing::Waiting
        );
    }

    #[test]
    fn the_chat_store_supplies_retired_landings_archives_and_deletions() {
        let nothing = manager_landing_record(&snapshot(Vec::new()), FIRST);
        assert_eq!(
            standing(&present(), &nothing, crate::landing_wait::Until::Landed),
            Standing::Waiting
        );
        let merged = StoredChatFacts {
            merged: Some("d".repeat(40)),
            archived: true,
            ..present()
        };
        assert_eq!(
            standing(&merged, &nothing, crate::landing_wait::Until::Landed),
            Standing::Landed("d".repeat(40))
        );
        let archived = StoredChatFacts {
            archived: true,
            ..present()
        };
        assert!(
            matches!(standing(&archived, &nothing, crate::landing_wait::Until::Landed), Standing::Stopped(reason) if reason.contains("archived"))
        );
        let deleted = StoredChatFacts::default();
        assert!(
            matches!(standing(&deleted, &nothing, crate::landing_wait::Until::Landed), Standing::Stopped(reason) if reason.contains("deleted"))
        );
        // Archived with approved work still on its way can still land.
        let travelling = manager_landing_record(
            &snapshot(vec![proposal(FIRST, "p-1", 1, ProposalStatus::Queued)]),
            FIRST,
        );
        assert_eq!(
            standing(&archived, &travelling, crate::landing_wait::Until::Landed),
            Standing::Waiting
        );
    }

    #[test]
    fn a_record_from_a_window_is_validated_before_it_is_believed() {
        let mut record = ManagerLandingRecord {
            submission: None,
            landed_repositories: Vec::new(),
            chat: FIRST.to_owned(),
            landed_oid: Some("d".repeat(40)),
            pending: false,
            done: false,
            stopped: None,
        };
        record.validate().unwrap();
        record.landed_oid = Some("main".to_owned());
        assert!(record.validate().is_err());
        record.landed_oid = None;
        record.stopped = Some("two\nlines".to_owned());
        assert!(record.validate().is_err());
        record.stopped = Some("x".repeat(MAX_STOP_REASON_BYTES + 1));
        assert!(record.validate().is_err());
        record.stopped = Some(reason_text(&"x".repeat(MAX_STOP_REASON_BYTES + 1)));
        record.validate().unwrap();
        record.chat = "chat-7".to_owned();
        assert!(record.validate().is_err());
    }

    #[test]
    fn an_agent_that_stopped_is_named_by_what_its_chat_left_behind() {
        for (left, says) in [
            (
                LeftBehind::Nothing,
                "its agent stopped without committing anything",
            ),
            (
                LeftBehind::Uncommitted,
                "its agent stopped with uncommitted changes and no commit its gate accepted",
            ),
            (
                LeftBehind::Unaccepted,
                "its agent stopped without a commit its gate accepted",
            ),
        ] {
            let reason = agent_stopped_reason(left);
            assert_eq!(reason, says);
            assert!(reason.starts_with(AGENT_STOPPED_REASON));
            ManagerLandingRecord {
                submission: None,
                chat: FIRST.to_owned(),
                landed_oid: None,
                pending: false,
                done: false,
                stopped: Some(reason),
                landed_repositories: Vec::new(),
            }
            .validate()
            .unwrap();
        }
    }

    /// The longest wait a call can make, every chat stopped for the longest
    /// reason kept, still fits the ordinary sidecar.
    #[test]
    fn the_largest_wait_fits_its_sidecar() {
        let wait = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: WakeOn::Any,
            until: crate::landing_wait::Until::Landed,
            chats: (0..MAX_WAITED_CHATS)
                .map(|n| WaitedChat {
                    submission: None,
                    landed_repositories: Vec::new(),
                    chat: format!("{n:032x}"),
                    landed: None,
                    stopped: Some(reason_text(&"ü".repeat(MAX_STOP_REASON_BYTES))),
                    reported: None,
                    reviewed: false,
                    integrated: false,
                    done: false,
                })
                .collect(),
            woke: Some(LandingWake::Stopped),
            restarted: true,
        };
        wait.validate().unwrap();
        let bytes = serde_json::to_vec(&wait).unwrap();
        assert!(
            bytes.len() as u64 <= crate::MAX_CHAT_SIDECAR_BYTES,
            "{} bytes",
            bytes.len()
        );
        assert_eq!(
            serde_json::from_slice::<DurableLandingWait>(&bytes).unwrap(),
            wait
        );
    }

    #[test]
    fn a_wait_settles_on_any_stopped_chat_or_once_every_chat_landed() {
        let mut wait = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: vec![WaitedChat::waiting(FIRST), WaitedChat::waiting(SECOND)],
            woke: None,
            restarted: false,
        };
        assert_eq!(wait.settled(), None);
        wait.chats[0] = WaitedChat::with_standing(FIRST, &Standing::Landed("d".repeat(40)));
        assert_eq!((wait.settled(), wait.landed()), (None, 1));
        wait.chats[1] = WaitedChat::with_standing(SECOND, &Standing::Landed("e".repeat(40)));
        assert_eq!(wait.settled(), Some(LandingWake::Landed));
        wait.chats[1] =
            WaitedChat::with_standing(SECOND, &Standing::Stopped("it was archived".to_owned()));
        assert_eq!(wait.settled(), Some(LandingWake::Stopped));
        let duplicate = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            chats: vec![WaitedChat::waiting(FIRST), WaitedChat::waiting(FIRST)],
            ..wait
        };
        assert!(duplicate.validate().is_err());
    }

    /// The continuation names every chat's standing, as a link and with its
    /// transcript, and is the same text however often it is rendered.
    #[test]
    fn the_continuation_names_each_chat_its_standing_and_its_transcript() {
        let directory = std::path::Path::new("/chats");
        let transcripts = test_transcripts(directory);
        let wait = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on: crate::landing_wait::WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: vec![
                WaitedChat::with_standing(FIRST, &Standing::Landed("d".repeat(40))),
                WaitedChat::with_standing(
                    SECOND,
                    &Standing::Stopped("it was archived before its work landed".to_owned()),
                ),
            ],
            woke: Some(LandingWake::Stopped),
            restarted: true,
        };
        let text = continuation(&wait, &transcripts);
        assert_eq!(text, continuation(&wait, &transcripts));
        assert!(text.starts_with("Mutator resumed this conversation from its wait for other chats to land.\nSeedDesk was restarted"), "{text}");
        assert!(text.contains(&format!(
            "[chat {FIRST}](chat:{FIRST}) landed on canonical in {}. Transcript: /chats/{FIRST}.jsonl",
            "d".repeat(40)
        )), "{text}");
        assert!(text.contains(&format!(
            "[chat {SECOND}](chat:{SECOND}) has not landed: it was archived before its work landed. Transcript: /chats/{SECOND}.jsonl"
        )), "{text}");
        assert!(
            text.contains("can no longer land without someone acting"),
            "{text}"
        );
        assert!(text.contains("Waiting accepted nothing"), "{text}");
        // The reports are read through the reader that replays a transcript
        // as the Mutator does, which a raw `.jsonl` read is not.
        assert!(
            text.contains("`python3 scripts/chat_transcript.py IDENTITY --answers-only --last 1`"),
            "{text}"
        );

        let ring = crate::wait_graph::ring_reason(&[]);
        let woken = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            chats: vec![
                WaitedChat::with_standing(FIRST, &Standing::Stopped(ring.clone())),
                WaitedChat::waiting(SECOND),
            ],
            restarted: false,
            ..wait.clone()
        };
        woken.validate().unwrap();
        let told = continuation(&woken, &transcripts);
        assert!(
            told.contains(
                "no chat in that ring could ever have been resumed: Mutator woke every chat in it."
            ),
            "{told}"
        );
        assert!(
            told.contains(&format!(
                "[chat {FIRST}](chat:{FIRST}) has not landed: {ring}. Transcript:"
            )),
            "{told}"
        );
        assert!(
            !told.contains("can no longer land without someone acting"),
            "{told}"
        );

        let stopped = agent_stopped_reason(LeftBehind::Nothing);
        let after_a_stop = DurableLandingWait {
            coordinator: false,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            chats: vec![
                WaitedChat::with_standing(FIRST, &Standing::Stopped(stopped)),
                WaitedChat::waiting(SECOND),
            ],
            restarted: false,
            ..wait.clone()
        };
        after_a_stop.validate().unwrap();
        let told = continuation(&after_a_stop, &transcripts);
        assert!(
            told.contains(&format!(
                "[chat {FIRST}](chat:{FIRST}) has not landed: its agent stopped without committing anything. Transcript:"
            )),
            "{told}"
        );
        assert!(
            told.contains("finished its turn with nothing on its way to land, so its work cannot land until someone writes to it"),
            "{told}"
        );
        assert!(!told.contains("no chat in that ring"), "{told}");

        let names = |chat: &str| (chat == FIRST).then(|| "Wave [one]".to_owned());
        let notice = notice(&wait, &names);
        assert!(
            notice.starts_with("Agent parked until 2 other chats' work has landed: 1 of 2 so far."),
            "{notice}"
        );
        assert!(
            notice.contains(&format!("[Wave one](chat:{FIRST}) · landed in dddddddddd")),
            "{notice}"
        );
        assert!(
            notice.contains(&format!(
                "[chat {}](chat:{SECOND}) · cannot land",
                &SECOND[..8]
            )),
            "{notice}"
        );
    }

    #[test]
    fn held_or_declined_dependency_landing_reports_waiting_for_person() {
        use seeddesk_workflow::merge_manager_protocol::{
            DependencyApprovalKind, DependencyApprovalQuestion, DependencyApprovalRelease,
        };

        let integration_oid = "d".repeat(40);
        let integrated = proposal(
            FIRST,
            "dep-proposal",
            1,
            ProposalStatus::Integrated {
                integration_oid: integration_oid.clone(),
            },
        );
        let mut held = snapshot(vec![integrated.clone()]);
        held.phase = ManagerPhase::ReadyToLand {
            integration_oid: integration_oid.clone(),
        };
        held.dependency_approval = Some(DependencyApprovalQuestion {
            commit_oid: integration_oid.clone(),
            repositories: Vec::new(),
            holding: true,
            releases: vec![DependencyApprovalRelease {
                kind: DependencyApprovalKind::YoungRelease,
                ecosystem: "crates.io".to_owned(),
                name: "pin-project-lite".to_owned(),
                version: "0.2.19".to_owned(),
                sha256: "a".repeat(64),
                reason: "Young release.".to_owned(),
                eligible_date: Some("2027-01-01".to_owned()),
                listed: true,
                criteria: Vec::new(),
            }],
            refusals: Vec::new(),
            decline_operation_id: None,
        });
        let held_record = manager_record(&held, FIRST, None);
        assert!(held_record.pending);
        assert!(
            held_record
                .stopped
                .as_deref()
                .is_some_and(|reason| reason.contains("waiting for the person")),
            "{held_record:?}"
        );

        // Non-holding early question during validation does not stop the wait.
        let mut early = held.clone();
        early.dependency_approval.as_mut().unwrap().holding = false;
        assert!(manager_record(&early, FIRST, None).stopped.is_none());

        // Open decline repair chat also reports waiting for the person.
        let mut declined = snapshot(vec![integrated]);
        declined.phase = ManagerPhase::RepairingInChat {
            operation_id: "dep-decline-1".to_owned(),
            operation: GitOperationKind::DeclinedDependencyLanding,
            proposal_id: None,
            model: RepairModel::ClaudeOpus,
            attempt: 1,
            base_oid: integration_oid,
            incoming_oid: None,
            validation_output_path: None,
            repair_chat: None,
            instruction_id: None,
            notice: None,
            repositories: Vec::new(),
        };
        let declined_record = manager_record(&declined, FIRST, None);
        assert!(declined_record.pending);
        assert!(
            declined_record
                .stopped
                .as_deref()
                .is_some_and(|reason| reason.contains("waiting for the person")),
            "{declined_record:?}"
        );
    }
}

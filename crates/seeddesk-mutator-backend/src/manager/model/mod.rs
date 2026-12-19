use super::{
    limits::{MANAGER_STATUS_TEXT_BYTES, MANAGER_VALIDATION_PHASE_TEXT_BYTES},
    presentation::{
        count_remaining_merges, manager_validation_title_with_phase, remaining_merges_count,
        remaining_merges_label, GateEstimate, GateEta, GateWhereabouts, ProposalNames,
    },
};
use seeddesk_workflow::{
    live_gate::{self, GateJobCounts, LiveGateState},
    merge_manager_protocol::{
        DependencyApprovalQuestion, ManagerEvent, ManagerPhase, ManagerResponse, ManagerSnapshot,
        ProposalStatus,
    },
    sdscheduler_ipc::OverallStatus,
};
use std::{collections::VecDeque, sync::Arc};

mod allocation;
mod entry;
mod history;
mod projection;
pub use allocation::*;
pub use entry::*;

#[derive(Debug)]
pub enum ManagerFeedMessage {
    Payload(ManagerResponse),
    /// Events the manager sent back to back, oldest first: what a window
    /// that connects is replayed arrives this way rather than one frame-loop
    /// turn's share of messages at a time.
    Events(Vec<ManagerEvent>),
    Offline(String),
}

/// Offer to stop the active validation run; carries `oid` and `attempt` from the rendered snapshot
/// so a press targets the run the user saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoppableValidation {
    pub oid: String,
    pub attempt: u32,
    pub queued: usize,
}

/// Active validation gate state kept separate from the cached `phase` string because ETA freshness
/// against wall-clock time must be re-evaluated on every read.
#[derive(Clone, Debug)]
pub struct LiveManagerGate {
    oid: String,
    attempt: u32,
    /// Last `SDScheduler` observation for this attempt; preserved across transient scheduler
    /// statuses missing the record (e.g., feed reconnect) until superseded or the attempt ends.
    observed: Option<ObservedValidation>,
    /// Gate failures accumulated across repairs in the current batch before this run; resets only
    /// when new work is merged in.
    failures_since_merge: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedValidation {
    /// Absent while the estimate is still being made.
    finish_unix_ms: Option<u64>,
    whereabouts: GateWhereabouts,
    jobs: Option<GateJobCounts>,
    /// Whether the validation gate is waiting in `SDScheduler` before its
    /// first job starts.
    queued: bool,
    /// Failing checks observed while the validation gate continues running.
    failed_checks: Option<u32>,
}

impl ObservedValidation {
    fn of(live: &LiveGateState) -> Self {
        Self {
            finish_unix_ms: live.finish_unix_ms,
            whereabouts: GateWhereabouts {
                phase: live
                    .phase
                    .as_deref()
                    .map(|phase| bounded_manager_text(phase, MANAGER_VALIDATION_PHASE_TEXT_BYTES)),
                repetition: live
                    .repetition
                    .map(|repetition| (repetition.index, repetition.of)),
            },
            jobs: live.jobs.filter(GateJobCounts::is_plausible),
            queued: live.queued,
            failed_checks: live.failed_checks.filter(|count| *count > 0),
        }
    }
}

impl LiveManagerGate {
    /// Returns the active `LiveManagerGate` for `Validating` phases (otherwise `None`), carrying
    /// over `previous.observed` only when `(oid, attempt)` matches.
    fn of(phase: &ManagerPhase, previous: Option<&Self>) -> Option<Self> {
        match phase {
            ManagerPhase::Validating {
                oid,
                attempt,
                failures_since_merge,
                ..
            } => Some(Self {
                oid: oid.clone(),
                attempt: *attempt,
                observed: previous
                    .filter(|previous| previous.oid == *oid && previous.attempt == *attempt)
                    .and_then(|previous| previous.observed.clone()),
                failures_since_merge: *failures_since_merge,
            }),
            _ => None,
        }
    }

    /// Returns the run's finish estimate solely from the job gate's recorded job-duration estimate
    /// in `SDScheduler`; nothing else computes an ETA.
    fn estimate(&self, now_unix_ms: u64) -> Option<GateEstimate> {
        let observed = self.observed.as_ref()?;
        Some(match observed.finish_unix_ms {
            Some(finish_unix_ms) => GateEstimate::Finish(GateEta {
                finish_unix_ms,
                now_unix_ms,
            }),
            None => GateEstimate::Estimating(observed.whereabouts.clone()),
        })
    }

    fn jobs(&self) -> Option<&GateJobCounts> {
        self.observed.as_ref()?.jobs.as_ref()
    }

    fn queued(&self) -> bool {
        self.observed
            .as_ref()
            .is_some_and(|observed| observed.queued)
    }

    fn failed_checks(&self) -> Option<u32> {
        self.observed.as_ref()?.failed_checks
    }

    fn stage_phase(&self) -> Option<&str> {
        self.observed.as_ref()?.whereabouts.phase.as_deref()
    }

    fn attempt_id(&self) -> String {
        live_gate::manager_attempt(&self.oid, self.attempt)
    }

    fn observe(&mut self, live: &LiveGateState) -> bool {
        let observed = ObservedValidation::of(live);
        if self.observed.as_ref() == Some(&observed) {
            return false;
        }
        self.observed = Some(observed);
        true
    }
}

#[derive(Debug)]
pub struct MergeManagerModel {
    pub online: bool,
    pub phase: String,
    pub phase_source: Option<seeddesk_locale::messages::OwnedMessage>,
    /// Transient status override (error, accepted action, offline, or pre-snapshot phase) not
    /// carried by `snapshot`; `None` lets `Self::detail` read from `snapshot`.
    note: Option<String>,
    pub snapshot: Option<Arc<ManagerSnapshot>>,
    /// Pre-measured retained bytes of `snapshot` (computed before moving it here) so total model
    /// memory is tracked independently of history's byte budget.
    pub snapshot_retained_bytes: usize,
    pub snapshot_event_watermark: Option<u64>,
    /// Newest event ID for an unseen proposal; cleared once a snapshot at or past this watermark
    /// arrives.
    unapplied_event_id: Option<u64>,
    pub last_event_id: Option<u64>,
    /// Manager incarnation ID; event IDs are monotonic only within one `boot_id`, so `boot_id`
    /// governs resets when a replacement manager starts from a repaired/recreated state directory.
    pub boot_id: Option<String>,
    /// Active validation gate state; only this field can carry an ETA, so no other model field
    /// needs re-evaluation as wall-clock time advances.
    live_gate: Option<LiveManagerGate>,
    /// Which repetition the manager's Flake Gate stage runs, as that stage's
    /// attempt record in `SDScheduler` last named it.
    flake_repetition: Option<u32>,
    /// History entries kept in stable timestamp order regardless of arrival order; each entry
    /// aggregates all notes and child gate outputs of one action.
    pub entries: VecDeque<ManagerEntry>,
    /// What every entry in `entries` retains, kept as entries change so that
    /// taking in one event never has to measure the whole list again.
    entry_bytes: usize,
    /// The entry everything the manager records now joins.
    pub current: Option<u64>,
    next_key: u64,
}

impl Default for MergeManagerModel {
    fn default() -> Self {
        Self {
            online: false,
            phase: "Manager offline".to_owned(),
            phase_source: Some(seeddesk_mutator_locale::panels::message(
                "manager.offline",
                &[],
            )),
            note: Some("Waiting for the merge-manager service".to_owned()),
            snapshot: None,
            snapshot_retained_bytes: 0,
            snapshot_event_watermark: None,
            unapplied_event_id: None,
            last_event_id: None,
            boot_id: None,
            live_gate: None,
            flake_repetition: None,
            entries: VecDeque::new(),
            entry_bytes: 0,
            current: None,
            next_key: 1,
        }
    }
}

impl MergeManagerModel {
    #[cfg(any(test, feature = "test-support"))]
    pub fn apply_feed(&mut self, message: ManagerFeedMessage) {
        drop(self.apply_feed_and_take_snapshot(message));
    }

    /// Applies one feed item and returns its `Arc<ManagerSnapshot>` only if accepted as bounded
    /// state authority; cleanup and chat-adoption callers must use this instead of raw wire state.
    pub fn apply_feed_and_take_snapshot(
        &mut self,
        message: ManagerFeedMessage,
    ) -> Option<Arc<ManagerSnapshot>> {
        match message {
            ManagerFeedMessage::Payload(payload) => self.apply_payload_and_take_snapshot(payload),
            ManagerFeedMessage::Events(events) => {
                self.online = true;
                for event in &events {
                    self.apply_event(event);
                }
                None
            }
            ManagerFeedMessage::Offline(detail) => {
                self.online = false;
                self.phase = "Manager offline".to_owned();
                self.phase_source = Some(seeddesk_mutator_locale::panels::message(
                    "manager.offline",
                    &[],
                ));
                self.live_gate = None;
                self.note = Some(bounded_manager_text(&detail, MANAGER_STATUS_TEXT_BYTES));
                // Mark stopped while offline, but keep the current entry so reconnection continues
                // it.
                if let Some(index) = self.current_position() {
                    self.entries[index].running = false;
                }
                None
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn apply_payload(&mut self, payload: ManagerResponse) {
        drop(self.apply_payload_and_take_snapshot(payload));
    }

    /// Returns entries newest-first without sorting (`entries` is already timestamp-ordered),
    /// preserving original recording order among entries sharing the same millisecond.
    pub fn entries(&self) -> Vec<&ManagerEntry> {
        let mut newest_first = Vec::with_capacity(self.entries.len());
        let mut end = self.entries.len();
        while let Some(last) = end.checked_sub(1) {
            let timestamp = self.entries[last].timestamp_unix_ms;
            let start = self
                .entries
                .range(..last)
                .rposition(|entry| entry.timestamp_unix_ms != timestamp)
                .map_or(0, |before| before + 1);
            newest_first.extend(self.entries.range(start..end));
            end = start;
        }
        newest_first
    }

    pub fn entry(&self, key: u64) -> Option<&ManagerEntry> {
        self.entries.iter().find(|entry| entry.key == key)
    }

    pub fn remaining_merges(&self) -> Option<usize> {
        self.snapshot
            .as_ref()
            .map(|snapshot| count_remaining_merges(&snapshot.proposals))
    }

    /// Wait for a fresh snapshot before cleanup because proposal-submitted events omit full
    /// proposal records.
    pub fn workspace_cleanup_snapshot(&self) -> Option<&ManagerSnapshot> {
        if !self.online {
            return None;
        }
        let watermark = self.snapshot_event_watermark?;
        if self.last_event_id.is_some_and(|event| event > watermark) {
            return None;
        }
        self.snapshot.as_deref()
    }

    /// Subheading line under the Merge Manager page title (preferring `note` over `snapshot`);
    /// computed live from `snapshot` so remaining-merge counts match the page and sidebar.
    pub fn detail(&self) -> String {
        self.named_detail(&ProposalNames::recorded(self.snapshot.as_deref()))
    }

    pub fn named_detail(&self, names: &ProposalNames<'_>) -> String {
        if let Some(note) = &self.note {
            return bounded_manager_text(&names.named_in(note), MANAGER_STATUS_TEXT_BYTES);
        }
        self.snapshot
            .as_deref()
            .map_or_else(String::new, |snapshot| {
                bounded_manager_text(
                    &crate::manager::canonical_manager_text(|| {
                        names.named_in(&self.phase_detail(snapshot)).into_owned()
                    }),
                    MANAGER_STATUS_TEXT_BYTES,
                )
            })
    }

    pub fn proposal_names<'a>(
        &'a self,
        chat_title: &'a dyn Fn(&str) -> Option<String>,
    ) -> ProposalNames<'a> {
        ProposalNames::new(self.snapshot.as_deref(), chat_title)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn say(&mut self, note: &str) {
        self.note = Some(bounded_manager_text(note, MANAGER_STATUS_TEXT_BYTES));
    }

    /// Formats the user-visible phase line with live job progress and ETA; evaluated against
    /// `now_unix_ms` on every read rather than baked into `self.phase` because ETA freshness
    /// changes with wall-clock time.
    pub fn phase_line(&self, now_unix_ms: u64) -> String {
        if self.online
            && self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.flake_gate.is_some())
        {
            return self.phase_detail(self.snapshot.as_deref().expect("flake snapshot checked"));
        }
        let Some(gate) = self.live_gate.as_ref() else {
            return super::presentation::manager_display_title(
                &self.phase,
                self.phase_source.as_ref(),
            );
        };
        manager_validation_title_with_phase(
            gate.jobs(),
            gate.estimate(now_unix_ms),
            Some(gate.failures_since_merge),
            gate.failed_checks(),
            gate.queued(),
            gate.stage_phase(),
        )
    }

    pub fn gate_in_progress(&self) -> bool {
        self.online && self.live_gate.is_some()
    }

    fn phase_detail(&self, snapshot: &ManagerSnapshot) -> String {
        match &snapshot.flake_gate {
            Some(flake) => super::presentation::manager_flake_detail(flake, self.flake_repetition),
            None => super::presentation::manager_phase_detail(snapshot),
        }
    }

    pub fn validation_attempt(&self) -> Option<String> {
        // A manager the window cannot hear runs no gate as far as it knows:
        // going offline forgets the live gate.
        self.live_gate.as_ref().map(LiveManagerGate::attempt_id)
    }

    pub fn observe_scheduler(&mut self, overall: &OverallStatus) -> bool {
        let flake_repetition = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.flake_gate.as_ref())
            .and_then(|flake| live_gate::observe_in(overall, &flake.attempt_id))
            .and_then(|live| live.repetition)
            .map(|repetition| repetition.index);
        let mut changed = flake_repetition != self.flake_repetition;
        self.flake_repetition = flake_repetition;
        if let Some(gate) = self.live_gate.as_mut() {
            changed |= live_gate::observe_in(overall, &gate.attempt_id())
                .is_some_and(|live| gate.observe(&live));
        }
        changed
    }

    /// Clears cached scheduler figures when the scheduler feed becomes unreadable so stale job
    /// counts and ETAs do not appear current; returns whether the phase line changed.
    pub fn forget_scheduler(&mut self) -> bool {
        let mut changed = self.flake_repetition.take().is_some();
        if let Some(gate) = self.live_gate.as_mut() {
            changed |= gate.observed.take().is_some();
        }
        changed
    }

    /// Gates and repo integrations can retire without an event, so keep refreshing until a snapshot
    /// confirms.
    pub fn progress_refresh_needed(&self) -> bool {
        self.gate_in_progress()
            || (self.online
                && self
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| !snapshot.integration.repositories.is_empty()))
    }

    pub fn sidebar_status(&self, now_unix_ms: u64) -> String {
        let phase = self.phase_line(now_unix_ms);
        match self.remaining_merges() {
            Some(remaining)
                if self.phase_source.as_ref()
                    == Some(&seeddesk_mutator_locale::panels::message(
                        super::presentation::manager_phase_key(&ManagerPhase::Idle),
                        &[],
                    )) =>
            {
                remaining_merges_label(remaining)
            }
            Some(remaining) => {
                format!("{phase}; {}", remaining_merges_label(remaining))
            }
            None => phase,
        }
    }

    /// Compact sidebar status for narrow buttons: shows remaining-merge count only while idle, and
    /// only the active phase while working (full text stays in the panel).
    pub fn sidebar_status_short(&self, now_unix_ms: u64) -> String {
        match self.remaining_merges() {
            Some(remaining)
                if self.phase_source.as_ref()
                    == Some(&seeddesk_mutator_locale::panels::message(
                        super::presentation::manager_phase_key(&ManagerPhase::Idle),
                        &[],
                    )) =>
            {
                remaining_merges_count(remaining)
            }
            _ => self.phase_line(now_unix_ms),
        }
    }
    /// True when an event could not be applied to the current snapshot; a fresh snapshot is
    /// required or the sidebar shows no merge-lifecycle state for affected chats.
    pub fn snapshot_is_stale(&self) -> bool {
        self.unapplied_event_id.is_some()
    }
    /// Returns the phase when a repair chat's result awaits a decision; only models forbidden from
    /// making that change unattended ever pause here.
    pub fn unexpected_repair_decision(&self) -> Option<&ManagerPhase> {
        let snapshot = self.snapshot.as_deref()?;
        matches!(
            snapshot.phase,
            ManagerPhase::AwaitingUnexpectedRepairDecision { .. }
        )
        .then_some(&snapshot.phase)
    }

    /// The open dependency approval question carried by the latest snapshot,
    /// while one is active (either early during validation, held before
    /// landing, or alongside an open decline repair chat).
    pub fn dependency_approval(&self) -> Option<&DependencyApprovalQuestion> {
        self.snapshot.as_deref()?.dependency_approval.as_ref()
    }

    /// Returns the active validation if stoppable (any `Validating` phase); stopping merges queued
    /// work into a new commit or re-runs the same commit when the queue is empty.
    pub fn stoppable_validation(&self) -> Option<StoppableValidation> {
        let snapshot = self.snapshot.as_deref()?;
        let ManagerPhase::Validating { oid, attempt, .. } = &snapshot.phase else {
            return None;
        };
        let queued = snapshot
            .proposals
            .iter()
            .filter(|proposal| proposal.status == ProposalStatus::Queued)
            .count();
        Some(StoppableValidation {
            oid: oid.clone(),
            attempt: *attempt,
            queued,
        })
    }
}

//! Human-only VM lease state machine on the host's single serial event loop (I/O-free so grant vs.
//! archive cannot race). Authority uses two fences—epoch (burned before shutdown) and guest
//! incarnation—discarding stale worker results.

use std::{collections::VecDeque, fmt};

use serde::{Deserialize, Serialize};

/// How many lifecycle transitions one chat may make before the counter is
/// merely large. `u64` never wraps in practice; the saturation below only
/// keeps a pathological caller from ever reusing an epoch.
const MAX_LEASE_EPOCH: u64 = u64::MAX - 1;
/// Retains up to 8 finished lifecycle receipts so callers that lost the initial reply can recover
/// outcomes via `vm_status`/`vm_wait`. Diagnostic coordination state only, not authority.
const MAX_RETAINED_LIFECYCLE_OPERATIONS: usize = 8;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VmLifecycleKind {
    Boot,
    Pause,
    Reprovision,
}

impl VmLifecycleKind {
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Pause => "pause",
            Self::Reprovision => "reprovision",
        }
    }
}

/// A truthful phase of one asynchronous lifecycle operation. These are
/// intentionally coarser than the controller's implementation steps: each is
/// a useful answer to "what is the lab waiting for now?".
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VmLifecyclePhase {
    WaitingForSlot,
    PreparingGuest,
    StartingGuest,
    WaitingForGuest,
    InstallingCandidate,
    RestoringSession,
    StartingSeedDesk,
    WaitingForDesktop,
    ReadingCatalog,
    StoppingGuest,
    Ready,
    Idle,
    Degraded,
    Failed,
    Revoked,
}

impl VmLifecyclePhase {
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::WaitingForSlot => "waiting_for_slot",
            Self::PreparingGuest => "preparing_guest",
            Self::StartingGuest => "starting_guest",
            Self::WaitingForGuest => "waiting_for_guest",
            Self::InstallingCandidate => "installing_candidate",
            Self::RestoringSession => "restoring_session",
            Self::StartingSeedDesk => "starting_seeddesk",
            Self::WaitingForDesktop => "waiting_for_desktop",
            Self::ReadingCatalog => "reading_catalog",
            Self::StoppingGuest => "stopping_guest",
            Self::Ready => "ready",
            Self::Idle => "idle",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
            Self::Revoked => "revoked",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VmLifecycleOutcome {
    Ready,
    Idle,
    Degraded,
    Failed,
    Revoked,
}

impl VmLifecycleOutcome {
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Idle => "idle",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
            Self::Revoked => "revoked",
        }
    }

    #[must_use]
    pub const fn phase(self) -> VmLifecyclePhase {
        match self {
            Self::Ready => VmLifecyclePhase::Ready,
            Self::Idle => VmLifecyclePhase::Idle,
            Self::Degraded => VmLifecyclePhase::Degraded,
            Self::Failed => VmLifecyclePhase::Failed,
            Self::Revoked => VmLifecyclePhase::Revoked,
        }
    }
}

/// Transition receipt for provider coordination; `epoch` is deliberately omitted to stay inside the
/// trusted host. `operation_id` only coordinates waits—lease `epoch` remains the admission/fencing
/// authority.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VmLifecycleOperation {
    pub operation_id: String,
    pub operation: VmLifecycleKind,
    #[serde(skip)]
    pub epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<u64>,
    pub phase: VmLifecyclePhase,
    pub detail: String,
    /// Always serialized (including null) so readers distinguish in-flight from older producers
    /// missing the field.
    #[serde(default)]
    pub final_outcome: Option<VmLifecycleOutcome>,
}

impl VmLifecycleOperation {
    #[must_use]
    pub const fn finished(&self) -> bool {
        self.final_outcome.is_some()
    }
}

fn bounded_lifecycle_detail(detail: &str) -> String {
    const MAX_BYTES: usize = 1024;
    if detail.len() <= MAX_BYTES {
        return detail.to_owned();
    }
    let mut end = MAX_BYTES;
    while end > 0 && !detail.is_char_boundary(end) {
        end -= 1;
    }
    detail[..end].to_owned()
}

/// The most health or lifecycle failure detail retained in lease state. The
/// worker normally applies this same bound before publishing, but the lease is
/// the authoritative last copy and therefore enforces it independently.
pub const MAX_VM_FAILURE_BYTES: usize = 1024;

fn bounded_failure(reason: &str) -> String {
    if reason.len() <= MAX_VM_FAILURE_BYTES {
        return reason.to_owned();
    }
    let mut end = MAX_VM_FAILURE_BYTES;
    while end > 0 && !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VmPhase {
    Off,
    /// Human grant exists with no active guest holding a shared slot. Agents may boot an exact lab
    /// bundle without another press, and authoritative gates may use the slot meanwhile.
    Idle,
    /// A guest was requested beneath the human grant; the shared VM slot it
    /// needs is held by something else, and this request is waiting for one to
    /// free.
    Waiting,
    Booting,
    Ready,
    /// QEMU and SSH are usable, but the candidate SeedDesk session did not
    /// start or draw successfully. Diagnostic and lifecycle tools remain
    /// available so the failure can be investigated in place.
    Degraded,
    /// An agent paused or reprovisioned this incarnation. Authority for the
    /// human grant remains, but guest operations are fenced while QEMU is
    /// shut down and reaped.
    Pausing,
    /// The lease is already invalid and QEMU is being shut down and reaped.
    /// The slot is still held, because it is not free until the process it
    /// belongs to is gone.
    Stopping,
    /// The last attempt ended without a usable VM. Nothing is running, nothing
    /// is held, and the reason stands until a person asks again.
    Failed,
}

impl VmPhase {
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Idle => "idle",
            Self::Waiting => "waiting",
            Self::Booting => "booting",
            Self::Ready => "ready",
            Self::Degraded => "degraded",
            Self::Pausing => "pausing",
            Self::Stopping => "stopping",
            Self::Failed => "failed",
        }
    }

    /// Whether a run exists that a person could still take away.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Idle
                | Self::Waiting
                | Self::Booting
                | Self::Ready
                | Self::Degraded
                | Self::Pausing
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VmGrantRefusal {
    /// The chat is archived. Archive state is durable and authoritative; a
    /// control that was drawn before the chat was archived cannot outvote it.
    Archived,
    /// This chat already has one, or is still winding the last one down.
    AlreadyRunning(VmPhase),
}

impl fmt::Display for VmGrantRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Archived => formatter.write_str(
                "an archived chat cannot be granted a VM; unarchive it and press Grant VM again",
            ),
            Self::AlreadyRunning(VmPhase::Stopping) => formatter.write_str(
                "the previous VM is still shutting down; a new one can start once it has finished closing",
            ),
            Self::AlreadyRunning(phase) => {
                write!(formatter, "this chat already has a VM ({})", phase.wire())
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VmAccessRefusal {
    Unavailable(VmPhase),
    /// A lease existed and a person took it away, or archiving did.
    Revoked,
}

impl fmt::Display for VmAccessRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(VmPhase::Off) => formatter.write_str(
                "this chat has no VM. Only the person reading the chat can grant one, \
                 with the VM control at the top of the chat.",
            ),
            Self::Unavailable(VmPhase::Failed) => formatter.write_str(
                "this chat's last VM request failed and no VM is running. \
                 Only the person reading the chat can ask for another one.",
            ),
            Self::Unavailable(VmPhase::Idle) => formatter.write_str(
                "this chat's VM lab is granted but no guest is running. Use vm_boot_current to \
                 boot the exact committed revision, after `make vm-build` if it has no lab bundle.",
            ),
            Self::Unavailable(phase) => write!(
                formatter,
                "this chat's VM is not usable yet ({}). No tool call reaches a guest \
                 before it is ready.",
                phase.wire()
            ),
            Self::Revoked => formatter.write_str(
                "this chat's VM lease was taken away. Nothing reaches the guest, and \
                 only the person granting it again creates a new lease.",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VmRelease {
    /// A person cancelled a request that had not become usable yet.
    Cancelled,
    /// A person took a ready VM away.
    Revoked,
    Archived,
    HostShutdown,
}

impl VmRelease {
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Revoked => "revoked",
            Self::Archived => "archived",
            Self::HostShutdown => "host_shutdown",
        }
    }

    #[must_use]
    pub const fn outcome(self, slot_held: bool) -> &'static str {
        match (self, slot_held) {
            (Self::Cancelled, false) => "The VM request was cancelled.",
            (Self::Cancelled, true) => {
                "The VM request was cancelled. The VM is shutting down; another can start once it has finished closing."
            }
            (Self::Revoked, false) => "The VM was taken away.",
            (Self::Revoked, true) => {
                "The VM was taken away and is shutting down; another can start once it has finished closing."
            }
            (Self::Archived, false) => "Archiving this chat took its idle VM lab away.",
            (Self::Archived, true) => {
                "Archiving this chat took its VM away. It is shutting down; another VM can start once it has finished closing."
            }
            (Self::HostShutdown, false) => "The chat stopped, so its idle VM lab was released.",
            (Self::HostShutdown, true) => {
                "The chat stopped, so its VM is shutting down; another can start once it has finished closing."
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VmRun {
    /// The authority number this run was granted under. Nothing outside this
    /// run may ever carry it, and no later run may reuse it.
    pub epoch: u64,
    /// 0 when idle; increments per boot within a grant to fence stale QEMU replies.
    pub incarnation: u64,
    /// A fresh opaque nonce for the same grant. The epoch orders leases; the
    /// nonce is what a durable record and a diagnostic line name one by
    /// without disclosing how many leases a chat has had.
    pub nonce: String,
    pub phase: VmPhase,
    /// Cleared the instant a person takes this lease away, and before any
    /// shutdown starts. A run may still be `Ready` for the moments its worker
    /// needs to notice; it is no longer authority for anything.
    pub authorized: bool,
    /// The exact committed revision whose accepted or diagnostic bundle this
    /// guest boots. It stops a launch from silently running something else.
    pub revision_oid: Option<String>,
    /// Whether the current bundle also carries authoritative acceptance.
    /// Diagnostic lab bundles deliberately leave this false.
    pub accepted: bool,
    pub profile: String,
    pub ready_facts: Option<VmReadyFacts>,
    /// Tracks slot ownership independently of phase, since Waiting/Pausing can span slot
    /// acquisition/release.
    pub slot_held: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VmReadyFacts {
    /// 1-based shared VM slot index.
    pub slot: usize,
    /// The guest's viewport in guest pixels, which is the coordinate space
    /// every snapshot and pointer call uses.
    pub width: u32,
    pub height: u32,
    pub applications: Vec<String>,
    /// Inspectable scanout indices. A headless vkms guest intentionally has
    /// none while remaining reachable through command and diagnostic tools.
    pub outputs: Vec<u32>,
    /// Devices the completed boot actually provisioned and reached. These are
    /// facts about this incarnation, not promises inferred from a profile.
    pub touchscreen: bool,
    pub touchpad: bool,
    /// Whether a movement of the hand can be sent to this guest at all. The
    /// absolute device beside it states a place instead, and the desktop
    /// deliberately derives neither from the other.
    pub relative_pointer: bool,
    pub guest_output_audio: bool,
    pub stylus: bool,
    pub source_root: String,
    /// Whether the candidate SeedDesk session reached its first usable frame.
    pub desktop_ready: bool,
    /// Plain-language candidate startup failure when transport stayed usable.
    pub desktop_failure: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VmAuthority {
    pub epoch: u64,
    pub incarnation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VmFailure {
    pub epoch: u64,
    pub reason: String,
}

/// One chat's lease, and the only thing allowed to answer "may this call reach
/// a guest?".
#[derive(Debug)]
pub struct VmLeaseManager {
    next_epoch: u64,
    next_incarnation: u64,
    run: Option<VmRun>,
    archived: bool,
    failure: Option<VmFailure>,
    /// Bumped by every observable change, so a frontend can be told the chat
    /// moved without diffing the whole snapshot.
    revision: u64,
    /// Recent asynchronous boot, pause, and reprovision receipts. At most one
    /// is unfinished; a later admitted transition finishes its predecessor as
    /// superseded before becoming current.
    lifecycle_operations: VecDeque<VmLifecycleOperation>,
}

impl Default for VmLeaseManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VmLeaseManager {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_epoch: 1,
            next_incarnation: 1,
            run: None,
            archived: false,
            failure: None,
            revision: 0,
            lifecycle_operations: VecDeque::new(),
        }
    }

    #[must_use]
    pub const fn archived(&self) -> bool {
        self.archived
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn phase(&self) -> VmPhase {
        match &self.run {
            Some(run) => run.phase,
            None if self.failure.is_some() => VmPhase::Failed,
            None => VmPhase::Off,
        }
    }

    #[must_use]
    pub fn run(&self) -> Option<&VmRun> {
        self.run.as_ref()
    }

    #[must_use]
    pub fn failure(&self) -> Option<&VmFailure> {
        self.failure.as_ref()
    }

    /// Recent lifecycle receipts, oldest first. Returning the bounded history
    /// lets a waiter recover the outcome of an operation that a later request
    /// superseded without treating an operation ID as authority.
    pub fn lifecycle_operations(&self) -> impl DoubleEndedIterator<Item = &VmLifecycleOperation> {
        self.lifecycle_operations.iter()
    }

    #[must_use]
    pub fn latest_lifecycle_operation(&self) -> Option<&VmLifecycleOperation> {
        self.lifecycle_operations.back()
    }

    #[must_use]
    pub fn active_lifecycle_operation(&self) -> Option<&VmLifecycleOperation> {
        self.lifecycle_operations
            .back()
            .filter(|operation| !operation.finished())
    }

    /// Records an already-admitted transition beneath the current grant. Supersedes any in-flight
    /// predecessor with a terminal failed outcome while keeping both receipts in bounded history.
    pub fn begin_lifecycle_operation(
        &mut self,
        operation_id: String,
        operation: VmLifecycleKind,
        epoch: u64,
        incarnation: Option<u64>,
        phase: VmLifecyclePhase,
        detail: String,
    ) -> bool {
        let authorized = self
            .run
            .as_ref()
            .is_some_and(|run| run.epoch == epoch && run.authorized);
        if !authorized
            || operation_id.len() != 32
            || !operation_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return false;
        }
        if let Some(previous) = self
            .lifecycle_operations
            .back_mut()
            .filter(|previous| !previous.finished())
        {
            previous.phase = VmLifecyclePhase::Failed;
            previous.detail =
                "A later lifecycle request replaced this operation before it finished.".to_owned();
            previous.final_outcome = Some(VmLifecycleOutcome::Failed);
        }
        self.lifecycle_operations.push_back(VmLifecycleOperation {
            operation_id,
            operation,
            epoch,
            incarnation,
            phase,
            detail: bounded_lifecycle_detail(&detail),
            final_outcome: None,
        });
        while self.lifecycle_operations.len() > MAX_RETAINED_LIFECYCLE_OPERATIONS {
            self.lifecycle_operations.pop_front();
        }
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Advance the exact current operation. Epoch and incarnation are checked
    /// independently of the opaque ID, so a stale worker report cannot move a
    /// later guest's progress.
    pub fn advance_lifecycle_operation(
        &mut self,
        operation_id: &str,
        epoch: u64,
        incarnation: Option<u64>,
        phase: VmLifecyclePhase,
        detail: String,
    ) -> bool {
        let Some(operation) = self.lifecycle_operations.iter_mut().find(|operation| {
            operation.operation_id == operation_id
                && operation.epoch == epoch
                && !operation.finished()
        }) else {
            return false;
        };
        let Some(reported) = incarnation else {
            return false;
        };
        if operation
            .incarnation
            .is_some_and(|expected| expected != reported)
        {
            return false;
        }
        operation.incarnation = Some(reported);
        let detail = bounded_lifecycle_detail(&detail);
        if operation.phase == phase && operation.detail == detail {
            return false;
        }
        operation.phase = phase;
        operation.detail = detail;
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Finish the exact operation with one of the contract's terminal
    /// outcomes. A terminal receipt is immutable: a late worker event cannot
    /// turn failure or revocation back into optimistic success.
    pub fn finish_lifecycle_operation(
        &mut self,
        operation_id: &str,
        epoch: u64,
        outcome: VmLifecycleOutcome,
        detail: String,
    ) -> bool {
        let Some(operation) = self.lifecycle_operations.iter_mut().find(|operation| {
            operation.operation_id == operation_id
                && operation.epoch == epoch
                && !operation.finished()
        }) else {
            return false;
        };
        operation.phase = outcome.phase();
        operation.detail = bounded_lifecycle_detail(&detail);
        operation.final_outcome = Some(outcome);
        self.revision = self.revision.saturating_add(1);
        true
    }

    pub fn finish_lifecycle_for_authority(
        &mut self,
        authority: VmAuthority,
        outcome: VmLifecycleOutcome,
        detail: String,
    ) -> bool {
        let Some(operation_id) = self
            .active_lifecycle_operation()
            .filter(|operation| {
                operation.epoch == authority.epoch
                    && operation.operation != VmLifecycleKind::Pause
                    && operation.incarnation == Some(authority.incarnation)
            })
            .map(|operation| operation.operation_id.clone())
        else {
            return false;
        };
        self.finish_lifecycle_operation(&operation_id, authority.epoch, outcome, detail)
    }

    pub fn advance_lifecycle_for_authority(
        &mut self,
        authority: VmAuthority,
        phase: VmLifecyclePhase,
        detail: String,
    ) -> bool {
        let Some(operation_id) = self
            .active_lifecycle_operation()
            .filter(|operation| {
                operation.epoch == authority.epoch
                    && operation.operation != VmLifecycleKind::Pause
                    && operation.incarnation == Some(authority.incarnation)
            })
            .map(|operation| operation.operation_id.clone())
        else {
            return false;
        };
        self.advance_lifecycle_operation(
            &operation_id,
            authority.epoch,
            Some(authority.incarnation),
            phase,
            detail,
        )
    }

    /// The last failure that explains the current status. A reachable degraded
    /// guest keeps its desktop health failure in the incarnation's ready facts;
    /// an idle or ended attempt uses the lease-level infrastructure failure.
    #[must_use]
    pub fn status_failure(&self) -> Option<&str> {
        self.run
            .as_ref()
            .and_then(|run| run.ready_facts.as_ref())
            .and_then(|facts| facts.desktop_failure.as_deref())
            .or_else(|| self.failure.as_ref().map(|failure| failure.reason.as_str()))
    }

    #[must_use]
    pub fn holds_resources(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.slot_held)
    }

    #[must_use]
    pub fn grant_available(&self) -> bool {
        !self.archived && self.run.is_none()
    }

    #[must_use]
    pub fn release_available(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.phase.is_live())
    }

    /// Take the chat's durable archive state. Archiving invalidates any lease
    /// immediately; unarchiving only lets a person ask again, and never
    /// resurrects the VM the chat had.
    pub fn set_archived(&mut self, archived: bool) -> Option<VmAuthority> {
        if self.archived == archived {
            return None;
        }
        self.archived = archived;
        self.revision = self.revision.saturating_add(1);
        if archived {
            self.release(VmRelease::Archived)
        } else {
            None
        }
    }

    /// Grants a VM on a fresh epoch and `nonce`; `nonce` is passed in so the state machine stays
    /// I/O-free and deterministic in tests.
    pub fn grant(&mut self, nonce: String) -> Result<VmRun, VmGrantRefusal> {
        if self.archived {
            return Err(VmGrantRefusal::Archived);
        }
        if let Some(run) = &self.run {
            return Err(VmGrantRefusal::AlreadyRunning(run.phase));
        }
        let epoch = self.next_epoch;
        self.next_epoch = self.next_epoch.saturating_add(1).min(MAX_LEASE_EPOCH);
        self.failure = None;
        let run = VmRun {
            epoch,
            incarnation: 0,
            nonce,
            phase: VmPhase::Idle,
            authorized: true,
            revision_oid: None,
            accepted: false,
            profile: "normal".to_owned(),
            ready_facts: None,
            slot_held: false,
            detail: Some("The VM lab is granted. No guest is using a shared slot.".to_owned()),
        };
        self.run = Some(run.clone());
        self.revision = self.revision.saturating_add(1);
        Ok(run)
    }

    pub fn begin_boot(
        &mut self,
        epoch: u64,
        revision_oid: String,
        accepted: bool,
        profile: String,
    ) -> Option<VmAuthority> {
        let run = self
            .run
            .as_mut()
            .filter(|run| run.epoch == epoch && run.authorized && run.phase == VmPhase::Idle)?;
        let incarnation = self.next_incarnation;
        self.next_incarnation = self.next_incarnation.saturating_add(1).min(MAX_LEASE_EPOCH);
        run.incarnation = incarnation;
        run.revision_oid = Some(revision_oid);
        run.accepted = accepted;
        run.profile = profile;
        run.ready_facts = None;
        run.slot_held = false;
        run.phase = VmPhase::Waiting;
        run.detail = Some("Waiting for a shared VM slot.".to_owned());
        self.failure = None;
        self.revision = self.revision.saturating_add(1);
        Some(VmAuthority { epoch, incarnation })
    }

    /// Update the actionable explanation of an idle granted lab without
    /// manufacturing a failed guest incarnation.
    pub fn note_idle_detail(&mut self, epoch: u64, detail: String) -> bool {
        let Some(run) = self
            .run
            .as_mut()
            .filter(|run| run.epoch == epoch && run.authorized && run.phase == VmPhase::Idle)
        else {
            return false;
        };
        if run.detail.as_deref() == Some(detail.as_str()) {
            return false;
        }
        run.detail = Some(detail);
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Pause or freshly reprovision the current guest while retaining the
    /// person's grant. The worker still has to reap QEMU before the lab is
    /// idle and the slot truly free.
    pub fn pause(&mut self, authority: VmAuthority, detail: String) -> bool {
        let Some(run) = self.run.as_mut().filter(|run| {
            run.epoch == authority.epoch
                && run.incarnation == authority.incarnation
                && run.authorized
        }) else {
            return false;
        };
        if !matches!(
            run.phase,
            VmPhase::Waiting | VmPhase::Booting | VmPhase::Ready | VmPhase::Degraded
        ) {
            return false;
        }
        run.phase = VmPhase::Pausing;
        run.ready_facts = None;
        run.detail = Some(detail);
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Invalidates the lease and returns the run's worker authority to stop. Authority is revoked
    /// before shutdown begins so tool calls arriving mid-teardown are refused rather than raced.
    pub fn release(&mut self, reason: VmRelease) -> Option<VmAuthority> {
        let run = self.run.as_mut()?;
        if !run.phase.is_live() {
            return None;
        }
        let authority = VmAuthority {
            epoch: run.epoch,
            incarnation: run.incarnation,
        };
        run.authorized = false;
        run.phase = VmPhase::Stopping;
        run.ready_facts = None;
        run.detail = Some(reason.outcome(run.slot_held).to_owned());
        // Burn the current number as well, so no later grant can be confused
        // with this one by a message that was already in flight.
        self.next_epoch = self.next_epoch.saturating_add(1).min(MAX_LEASE_EPOCH);
        self.revision = self.revision.saturating_add(1);
        if let Some(operation_id) = self
            .active_lifecycle_operation()
            .filter(|operation| operation.epoch == authority.epoch)
            .map(|operation| operation.operation_id.clone())
        {
            let _ = self.finish_lifecycle_operation(
                &operation_id,
                authority.epoch,
                VmLifecycleOutcome::Revoked,
                "The VM lab grant ended before this operation finished.".to_owned(),
            );
        }
        Some(authority)
    }

    pub fn note_slot_held(&mut self, authority: VmAuthority, slot: usize) -> bool {
        let Some(run) = self
            .run
            .as_mut()
            .filter(|run| run.epoch == authority.epoch && run.incarnation == authority.incarnation)
        else {
            return false;
        };
        if run.phase != VmPhase::Waiting {
            return false;
        }
        run.slot_held = true;
        run.phase = VmPhase::Booting;
        run.detail = Some(format!("Starting the guest in shared VM slot {slot}."));
        self.revision = self.revision.saturating_add(1);
        true
    }

    pub fn note_waiting(&mut self, authority: VmAuthority, detail: String) -> bool {
        let Some(run) = self
            .run
            .as_mut()
            .filter(|run| run.epoch == authority.epoch && run.incarnation == authority.incarnation)
        else {
            return false;
        };
        if run.phase != VmPhase::Waiting || run.detail.as_deref() == Some(detail.as_str()) {
            return false;
        }
        run.detail = Some(detail);
        self.revision = self.revision.saturating_add(1);
        true
    }

    pub fn note_ready(&mut self, authority: VmAuthority, facts: &VmReadyFacts) -> bool {
        let Some(run) = self
            .run
            .as_mut()
            .filter(|run| run.epoch == authority.epoch && run.incarnation == authority.incarnation)
        else {
            return false;
        };
        if run.phase != VmPhase::Booting || !run.authorized {
            return false;
        }
        let mut stored_facts = facts.clone();
        stored_facts.desktop_failure = if facts.desktop_ready {
            None
        } else {
            facts.desktop_failure.as_deref().map(bounded_failure)
        };
        run.phase = if stored_facts.desktop_ready {
            VmPhase::Ready
        } else {
            VmPhase::Degraded
        };
        run.detail = Some(format!(
            "Slot {}, {}x{} guest pixels, {} application(s).{}",
            stored_facts.slot,
            stored_facts.width,
            stored_facts.height,
            stored_facts.applications.len(),
            stored_facts.desktop_failure.as_ref().map_or("", |_| {
                " SeedDesk needs attention; guest diagnostics remain available."
            })
        ));
        run.ready_facts = Some(stored_facts);
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Refresh desktop health after an in-guest SeedDesk or operating-system
    /// restart without replacing the incarnation or its other boot facts.
    pub fn note_health(
        &mut self,
        authority: VmAuthority,
        desktop_ready: bool,
        desktop_failure: Option<String>,
    ) -> bool {
        let Some(run) = self.run.as_mut().filter(|run| {
            run.epoch == authority.epoch
                && run.incarnation == authority.incarnation
                && run.authorized
                && matches!(run.phase, VmPhase::Ready | VmPhase::Degraded)
        }) else {
            return false;
        };
        let Some(facts) = run.ready_facts.as_mut() else {
            return false;
        };
        facts.desktop_ready = desktop_ready;
        if desktop_ready {
            // A successful recovery is the explicit point at which the prior
            // health failure stops explaining current status.
            facts.desktop_failure = None;
        } else if let Some(desktop_failure) = desktop_failure {
            facts.desktop_failure = Some(bounded_failure(&desktop_failure));
        }
        // A degraded observation with no new explanation must not erase the
        // useful bounded reason an earlier lifecycle result already published.
        run.phase = if desktop_ready {
            VmPhase::Ready
        } else {
            VmPhase::Degraded
        };
        run.detail = Some(format!(
            "Slot {}, {}x{} guest pixels, {} application(s).{}",
            facts.slot,
            facts.width,
            facts.height,
            facts.applications.len(),
            facts.desktop_failure.as_ref().map_or("", |_| {
                " SeedDesk needs attention; guest diagnostics remain available."
            })
        ));
        self.revision = self.revision.saturating_add(1);
        true
    }

    pub fn note_failed(&mut self, authority: VmAuthority, reason: String) -> bool {
        let Some(run) = self
            .run
            .as_mut()
            .filter(|run| run.epoch == authority.epoch && run.incarnation == authority.incarnation)
        else {
            return false;
        };
        if !run.authorized || run.phase == VmPhase::Stopping {
            return false;
        }
        run.phase = VmPhase::Idle;
        run.incarnation = 0;
        run.ready_facts = None;
        run.slot_held = false;
        run.detail = Some(
            "The guest stopped after a VM infrastructure failure; the lab grant remains."
                .to_owned(),
        );
        self.failure = Some(VmFailure {
            epoch: authority.epoch,
            reason: bounded_failure(&reason),
        });
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Handles worker failure whether authorized (keeping the grant as an idle lab with visible
    /// failure) or already releasing (acting as the terminal reap via `note_stopped` and hiding the
    /// now-irrelevant failure).
    pub fn note_worker_failed(&mut self, authority: VmAuthority, reason: String) -> bool {
        self.note_failed(authority, reason) || self.note_stopped(authority)
    }

    pub fn note_stopped(&mut self, authority: VmAuthority) -> bool {
        if !self.run.as_ref().is_some_and(|run| {
            run.epoch == authority.epoch && run.incarnation == authority.incarnation
        }) {
            return false;
        }
        if self
            .run
            .as_ref()
            .is_some_and(|run| run.phase == VmPhase::Stopping || !run.authorized)
        {
            self.run = None;
        } else if let Some(run) = self.run.as_mut() {
            run.phase = VmPhase::Idle;
            run.incarnation = 0;
            run.ready_facts = None;
            run.slot_held = false;
            run.detail = Some("The VM lab is granted. No guest is using a shared slot.".to_owned());
        }
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Record why the person's grant decision itself was refused before it
    /// could create a lab. Missing or stale bundles do not use this path: the
    /// human grant survives those as an idle lab.
    pub fn note_refusal(&mut self, reason: String) -> bool {
        if self.run.is_some() {
            return false;
        }
        self.failure = Some(VmFailure {
            epoch: 0,
            reason: bounded_failure(&reason),
        });
        self.revision = self.revision.saturating_add(1);
        true
    }

    /// Authorizes a bounded tool call or returns why it is refused. Sole gate for privileged VM
    /// requests; rechecks archive state rather than trusting UI control state.
    pub fn authorize(&self) -> Result<VmAuthority, VmAccessRefusal> {
        if self.archived {
            return Err(VmAccessRefusal::Revoked);
        }
        let Some(run) = &self.run else {
            return Err(VmAccessRefusal::Unavailable(self.phase()));
        };
        if !run.authorized {
            return Err(VmAccessRefusal::Revoked);
        }
        if !matches!(run.phase, VmPhase::Ready | VmPhase::Degraded) {
            return Err(VmAccessRefusal::Unavailable(run.phase));
        }
        Ok(VmAuthority {
            epoch: run.epoch,
            incarnation: run.incarnation,
        })
    }

    pub fn authorize_lifecycle(&self) -> Result<u64, VmAccessRefusal> {
        if self.archived {
            return Err(VmAccessRefusal::Revoked);
        }
        let Some(run) = &self.run else {
            return Err(VmAccessRefusal::Unavailable(self.phase()));
        };
        if !run.authorized || run.phase == VmPhase::Stopping {
            return Err(VmAccessRefusal::Revoked);
        }
        Ok(run.epoch)
    }

    #[must_use]
    pub fn accepts_result(&self, authority: VmAuthority) -> bool {
        !self.archived
            && self.run.as_ref().is_some_and(|run| {
                run.epoch == authority.epoch
                    && run.incarnation == authority.incarnation
                    && run.authorized
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        VmAccessRefusal, VmAuthority, VmGrantRefusal, VmLeaseManager, VmLifecycleKind,
        VmLifecycleOutcome, VmLifecyclePhase, VmPhase, VmReadyFacts, VmRelease,
        MAX_VM_FAILURE_BYTES,
    };

    fn ready_facts() -> VmReadyFacts {
        VmReadyFacts {
            slot: 1,
            width: 1920,
            height: 1080,
            applications: vec!["app-notepad".to_owned()],
            outputs: vec![0],
            touchscreen: true,
            relative_pointer: true,
            touchpad: true,
            guest_output_audio: true,
            stylus: false,
            source_root: "/home/seedtest/SeedDesk".to_owned(),
            desktop_ready: true,
            desktop_failure: None,
        }
    }

    fn granted(manager: &mut VmLeaseManager) -> u64 {
        manager.grant("nonce".to_owned()).unwrap().epoch
    }

    fn booting(manager: &mut VmLeaseManager) -> VmAuthority {
        let epoch = granted(manager);
        manager
            .begin_boot(epoch, "c0ffee".to_owned(), false, "normal".to_owned())
            .unwrap()
    }

    fn ready(manager: &mut VmLeaseManager) -> VmAuthority {
        let authority = booting(manager);
        assert!(manager.note_slot_held(authority, 1));
        assert!(manager.note_ready(authority, &ready_facts()));
        authority
    }

    #[test]
    fn a_human_grant_is_an_idle_lab_until_an_agent_boots_an_incarnation() {
        let mut manager = VmLeaseManager::new();
        assert_eq!(manager.phase(), VmPhase::Off);
        assert_eq!(
            manager.authorize(),
            Err(VmAccessRefusal::Unavailable(VmPhase::Off))
        );

        let epoch = granted(&mut manager);
        assert_eq!(manager.phase(), VmPhase::Idle);
        assert_eq!(manager.authorize_lifecycle(), Ok(epoch));
        assert!(!manager.holds_resources());

        let authority = manager
            .begin_boot(epoch, "c0ffee".to_owned(), false, "normal".to_owned())
            .unwrap();
        assert_eq!(manager.phase(), VmPhase::Waiting);
        assert!(
            !manager.holds_resources(),
            "requesting a guest does not claim a slot before the worker says it did"
        );
        assert_eq!(
            manager.authorize(),
            Err(VmAccessRefusal::Unavailable(VmPhase::Waiting))
        );

        assert!(manager.note_slot_held(authority, 2));
        assert_eq!(manager.phase(), VmPhase::Booting);
        assert!(manager.holds_resources());
        assert!(manager.note_ready(authority, &ready_facts()));
        assert_eq!(manager.phase(), VmPhase::Ready);
        assert_eq!(manager.authorize(), Ok(authority));
    }

    #[test]
    fn every_grant_takes_a_fresh_epoch_that_no_later_grant_reuses() {
        let mut manager = VmLeaseManager::new();
        let first = granted(&mut manager);
        let first_authority = VmAuthority {
            epoch: first,
            incarnation: 0,
        };
        assert_eq!(manager.release(VmRelease::Cancelled), Some(first_authority));
        assert!(manager.note_stopped(first_authority));
        let second = granted(&mut manager);
        assert!(second > first, "{second} must be beyond {first}");
        assert!(manager.release(VmRelease::Revoked).is_some());
        assert!(manager.note_stopped(VmAuthority {
            epoch: second,
            incarnation: 0,
        }));
        let third = granted(&mut manager);
        assert!(
            third > second + 1,
            "an invalidated epoch is burned as well, so {third} must skip past {second}"
        );
    }

    #[test]
    fn authority_ends_before_the_shutdown_it_causes() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        assert_eq!(manager.authorize(), Ok(authority));

        assert_eq!(manager.release(VmRelease::Revoked), Some(authority));
        assert_eq!(manager.phase(), VmPhase::Stopping);
        assert_eq!(manager.authorize(), Err(VmAccessRefusal::Revoked));
        assert!(!manager.accepts_result(authority));

        assert!(manager.note_stopped(authority));
        assert_eq!(manager.phase(), VmPhase::Off);
    }

    #[test]
    fn vm_shutdown_wording_names_no_slot_or_emulator() {
        let mut texts = [
            VmRelease::Cancelled,
            VmRelease::Revoked,
            VmRelease::Archived,
            VmRelease::HostShutdown,
        ]
        .into_iter()
        .flat_map(|release| [release.outcome(false), release.outcome(true)])
        .map(str::to_owned)
        .collect::<Vec<_>>();
        texts.push(VmGrantRefusal::AlreadyRunning(VmPhase::Stopping).to_string());
        for text in texts {
            let lowered = text.to_lowercase();
            assert!(
                !lowered.contains("slot") && !lowered.contains("qemu"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_slot_is_still_owed_while_a_revoked_run_is_reaped() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        manager.release(VmRelease::Revoked);
        assert!(manager.holds_resources());
        assert_eq!(
            manager.grant("second".to_owned()),
            Err(VmGrantRefusal::AlreadyRunning(VmPhase::Stopping))
        );
        manager.note_stopped(authority);
        assert!(!manager.holds_resources());
        assert!(manager.grant("second".to_owned()).is_ok());
    }

    #[test]
    fn cancelling_a_waiter_never_claims_shared_capacity() {
        let mut manager = VmLeaseManager::new();
        let authority = booting(&mut manager);
        assert_eq!(manager.phase(), VmPhase::Waiting);
        assert!(!manager.holds_resources());
        assert!(manager.pause(authority, "Cancel the waiting guest.".to_owned()));
        assert_eq!(manager.phase(), VmPhase::Pausing);
        assert!(!manager.holds_resources());
        assert!(manager.note_stopped(authority));
        assert_eq!(manager.phase(), VmPhase::Idle);
        assert!(!manager.holds_resources());
    }

    #[test]
    fn an_archived_chat_is_never_granted_one_however_the_request_arrives() {
        let mut manager = VmLeaseManager::new();
        manager.set_archived(true);
        assert_eq!(
            manager.grant("nonce".to_owned()),
            Err(VmGrantRefusal::Archived)
        );
        assert_eq!(manager.authorize(), Err(VmAccessRefusal::Revoked));
    }

    #[test]
    fn archiving_a_ready_chat_invalidates_it_immediately() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        assert_eq!(manager.set_archived(true), Some(authority));
        assert_eq!(manager.authorize(), Err(VmAccessRefusal::Revoked));
        assert_eq!(manager.phase(), VmPhase::Stopping);
        manager.note_stopped(authority);
        assert_eq!(manager.phase(), VmPhase::Off);
    }

    #[test]
    fn unarchiving_permits_a_later_grant_without_resurrecting_the_old_vm() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        manager.set_archived(true);
        manager.note_stopped(authority);
        assert_eq!(manager.set_archived(false), None);
        assert_eq!(manager.phase(), VmPhase::Off);
        assert_eq!(
            manager.authorize(),
            Err(VmAccessRefusal::Unavailable(VmPhase::Off))
        );
        assert!(manager.grant("again".to_owned()).is_ok());
    }

    #[test]
    fn a_grant_racing_an_archive_cannot_survive_it() {
        let mut manager = VmLeaseManager::new();
        // The person pressed Grant in one window and Archive in another. Both
        // reach the host's one serial loop; whichever is second wins, and the
        // lease never outlives the archive.
        let epoch = granted(&mut manager);
        assert_eq!(
            manager.set_archived(true),
            Some(VmAuthority {
                epoch,
                incarnation: 0,
            })
        );
        assert_eq!(manager.authorize(), Err(VmAccessRefusal::Revoked));
        // The other order: archive first, then the press that was already in
        // flight. It is refused outright.
        let mut manager = VmLeaseManager::new();
        manager.set_archived(true);
        assert!(manager.grant("late".to_owned()).is_err());
    }

    #[test]
    fn a_late_worker_report_for_a_replaced_incarnation_changes_nothing() {
        let mut manager = VmLeaseManager::new();
        let first = ready(&mut manager);
        assert!(manager.pause(first, "Pausing the VM.".to_owned()));
        assert!(manager.note_stopped(first));
        let second = manager
            .begin_boot(first.epoch, "decaf0".to_owned(), true, "full".to_owned())
            .unwrap();

        assert!(!manager.note_slot_held(first, 1));
        assert!(!manager.note_ready(first, &ready_facts()));
        assert!(!manager.note_failed(first, "stale".to_owned()));
        assert!(!manager.note_stopped(first));
        assert_eq!(manager.phase(), VmPhase::Waiting);
        assert!(manager.note_slot_held(second, 1));
        assert_ne!(first.incarnation, second.incarnation);
    }

    #[test]
    fn a_boot_that_completes_after_revocation_never_becomes_ready() {
        let mut manager = VmLeaseManager::new();
        let authority = booting(&mut manager);
        manager.note_slot_held(authority, 1);
        manager.release(VmRelease::Revoked);
        assert!(!manager.note_ready(authority, &ready_facts()));
        assert_eq!(manager.phase(), VmPhase::Stopping);
        assert_eq!(manager.authorize(), Err(VmAccessRefusal::Revoked));
    }

    #[test]
    fn a_worker_failure_while_release_is_reaping_completes_the_release() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        manager.release(VmRelease::Revoked);

        assert!(manager.note_worker_failed(authority, "QEMU exited".to_owned()));
        assert_eq!(manager.phase(), VmPhase::Off);
        assert!(manager.failure().is_none());
        assert!(!manager.holds_resources());
    }

    #[test]
    fn infrastructure_failure_returns_to_idle_without_consuming_the_grant() {
        let mut manager = VmLeaseManager::new();
        let authority = booting(&mut manager);
        assert!(manager.note_failed(authority, "no /dev/kvm".to_owned()));
        assert_eq!(manager.phase(), VmPhase::Idle);
        assert_eq!(
            manager.failure().map(|failure| failure.reason.as_str()),
            Some("no /dev/kvm")
        );
        assert_eq!(
            manager.authorize(),
            Err(VmAccessRefusal::Unavailable(VmPhase::Idle))
        );
        assert_eq!(manager.authorize_lifecycle(), Ok(authority.epoch));
        assert!(manager
            .begin_boot(
                authority.epoch,
                "decaf0".to_owned(),
                false,
                "normal".to_owned(),
            )
            .is_some());
    }

    #[test]
    fn candidate_failure_keeps_diagnostics_authorized() {
        let mut manager = VmLeaseManager::new();
        let authority = booting(&mut manager);
        manager.note_slot_held(authority, 1);
        let mut facts = ready_facts();
        facts.desktop_ready = false;
        facts.desktop_failure = Some("the candidate service exited".to_owned());
        assert!(manager.note_ready(authority, &facts));
        assert_eq!(manager.phase(), VmPhase::Degraded);
        assert_eq!(
            manager.status_failure(),
            Some("the candidate service exited")
        );
        assert_eq!(manager.authorize(), Ok(authority));
        assert!(manager.note_health(authority, true, None));
        assert_eq!(manager.phase(), VmPhase::Ready);
        assert!(manager.status_failure().is_none());
    }

    #[test]
    fn degraded_health_keeps_its_bounded_reason_until_recovery_or_a_new_incarnation() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        let restart_reason =
            "the guest never registered an active session on its launch VT".to_owned();
        assert!(manager.note_health(authority, false, Some(restart_reason.clone())));
        assert_eq!(manager.phase(), VmPhase::Degraded);
        assert_eq!(manager.status_failure(), Some(restart_reason.as_str()));

        assert!(manager.note_health(authority, false, None));
        assert_eq!(
            manager.status_failure(),
            Some(restart_reason.as_str()),
            "a reason-free degraded observation must not erase decisive evidence"
        );
        assert!(manager.note_health(authority, false, Some("a newer restart failed".repeat(100))));
        let superseding = manager.status_failure().unwrap();
        assert!(superseding.starts_with("a newer restart failed"));
        assert!(superseding.len() <= MAX_VM_FAILURE_BYTES);

        assert!(manager.note_health(authority, true, None));
        assert_eq!(manager.phase(), VmPhase::Ready);
        assert!(
            manager.status_failure().is_none(),
            "successful recovery clears the failure it superseded"
        );

        assert!(manager.note_health(
            authority,
            false,
            Some("this incarnation became unhealthy".to_owned())
        ));
        assert!(manager.pause(authority, "Replacing this guest.".to_owned()));
        assert!(manager.note_stopped(authority));
        let next = manager
            .begin_boot(
                authority.epoch,
                "decaf0".to_owned(),
                false,
                "normal".to_owned(),
            )
            .expect("the same human grant starts a new incarnation");
        assert_ne!(next.incarnation, authority.incarnation);
        assert!(
            manager.status_failure().is_none(),
            "a new disposable incarnation does not inherit its predecessor's health"
        );
    }

    #[test]
    fn a_refused_request_is_shown_where_the_person_pressed() {
        let mut manager = VmLeaseManager::new();
        assert!(manager.note_refusal("run make check first".to_owned()));
        assert_eq!(manager.phase(), VmPhase::Failed);
        assert_eq!(
            manager.failure().map(|failure| failure.reason.as_str()),
            Some("run make check first")
        );
        assert!(manager.grant_available(), "the person may always ask again");
        // A refusal never displaces a run: something that is already happening
        // is what the control has to keep showing.
        let epoch = granted(&mut manager);
        assert!(!manager.note_refusal("stale".to_owned()));
        assert_eq!(manager.phase(), VmPhase::Idle);
        assert!(manager.failure().is_none());
        assert!(manager
            .begin_boot(epoch, "c0ffee".to_owned(), false, "normal".to_owned(),)
            .is_some());
    }

    #[test]
    fn releasing_twice_asks_for_one_shutdown() {
        let mut manager = VmLeaseManager::new();
        let epoch = granted(&mut manager);
        assert_eq!(
            manager.release(VmRelease::Revoked),
            Some(VmAuthority {
                epoch,
                incarnation: 0,
            })
        );
        assert_eq!(manager.release(VmRelease::Revoked), None);
        assert_eq!(manager.release(VmRelease::Archived), None);
    }

    #[test]
    fn the_person_is_offered_exactly_the_control_the_phase_admits() {
        let mut manager = VmLeaseManager::new();
        assert!(manager.grant_available());
        assert!(!manager.release_available());
        let epoch = granted(&mut manager);
        assert!(!manager.grant_available());
        assert!(manager.release_available());
        let authority = manager
            .begin_boot(epoch, "c0ffee".to_owned(), false, "normal".to_owned())
            .unwrap();
        manager.note_slot_held(authority, 1);
        assert!(manager.release_available());
        manager.note_ready(authority, &ready_facts());
        assert!(manager.release_available());
        manager.release(VmRelease::Revoked);
        assert!(!manager.grant_available());
        assert!(!manager.release_available());
        manager.note_stopped(authority);
        assert!(manager.grant_available());
    }

    #[test]
    fn a_lifecycle_receipt_moves_only_with_its_exact_epoch_and_incarnation() {
        let mut manager = VmLeaseManager::new();
        let authority = booting(&mut manager);
        let operation_id = "0123456789abcdef0123456789abcdef";
        assert!(manager.begin_lifecycle_operation(
            operation_id.to_owned(),
            VmLifecycleKind::Boot,
            authority.epoch,
            Some(authority.incarnation),
            VmLifecyclePhase::WaitingForSlot,
            "Waiting for shared capacity.".to_owned(),
        ));
        assert!(!manager.advance_lifecycle_for_authority(
            VmAuthority {
                epoch: authority.epoch,
                incarnation: authority.incarnation + 1,
            },
            VmLifecyclePhase::StartingGuest,
            "stale".to_owned(),
        ));
        assert!(manager.advance_lifecycle_for_authority(
            authority,
            VmLifecyclePhase::StartingGuest,
            "Starting QEMU.".to_owned(),
        ));
        let operation = manager.latest_lifecycle_operation().unwrap();
        assert_eq!(operation.phase, VmLifecyclePhase::StartingGuest);
        assert_eq!(operation.final_outcome, None);

        assert!(manager.finish_lifecycle_for_authority(
            authority,
            VmLifecycleOutcome::Ready,
            "The guest and SeedDesk are ready.".to_owned(),
        ));
        let operation = manager.latest_lifecycle_operation().unwrap();
        assert_eq!(operation.phase, VmLifecyclePhase::Ready);
        assert_eq!(operation.final_outcome, Some(VmLifecycleOutcome::Ready));
        assert!(!manager.finish_lifecycle_for_authority(
            authority,
            VmLifecycleOutcome::Failed,
            "late failure".to_owned(),
        ));
    }

    #[test]
    fn a_later_transition_finishes_but_does_not_erase_the_operation_it_replaced() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        let boot_id = "11111111111111111111111111111111";
        let pause_id = "22222222222222222222222222222222";
        assert!(manager.begin_lifecycle_operation(
            boot_id.to_owned(),
            VmLifecycleKind::Boot,
            authority.epoch,
            Some(authority.incarnation),
            VmLifecyclePhase::WaitingForDesktop,
            "Waiting for the desktop.".to_owned(),
        ));
        assert!(manager.begin_lifecycle_operation(
            pause_id.to_owned(),
            VmLifecycleKind::Pause,
            authority.epoch,
            Some(authority.incarnation),
            VmLifecyclePhase::StoppingGuest,
            "Stopping the guest.".to_owned(),
        ));
        let operations = manager.lifecycle_operations().collect::<Vec<_>>();
        assert_eq!(operations.len(), 2);
        assert_eq!(operations[0].operation_id, boot_id);
        assert_eq!(
            operations[0].final_outcome,
            Some(VmLifecycleOutcome::Failed)
        );
        assert_eq!(operations[1].operation_id, pause_id);
        assert_eq!(operations[1].final_outcome, None);
    }

    #[test]
    fn ending_the_grant_wakes_an_operation_only_as_revoked() {
        let mut manager = VmLeaseManager::new();
        let authority = ready(&mut manager);
        assert!(manager.begin_lifecycle_operation(
            "abcdefabcdefabcdefabcdefabcdefab".to_owned(),
            VmLifecycleKind::Reprovision,
            authority.epoch,
            Some(authority.incarnation),
            VmLifecyclePhase::StoppingGuest,
            "Replacing the guest.".to_owned(),
        ));
        assert_eq!(manager.release(VmRelease::Revoked), Some(authority));
        let operation = manager.latest_lifecycle_operation().unwrap();
        assert_eq!(operation.phase, VmLifecyclePhase::Revoked);
        assert_eq!(operation.final_outcome, Some(VmLifecycleOutcome::Revoked));
        assert!(!manager.finish_lifecycle_for_authority(
            authority,
            VmLifecycleOutcome::Ready,
            "late optimistic success".to_owned(),
        ));
    }

    #[test]
    fn reprovision_rebinds_progress_once_to_the_fresh_incarnation() {
        let mut manager = VmLeaseManager::new();
        let old = ready(&mut manager);
        let operation_id = "33333333333333333333333333333333";
        assert!(manager.begin_lifecycle_operation(
            operation_id.to_owned(),
            VmLifecycleKind::Reprovision,
            old.epoch,
            None,
            VmLifecyclePhase::StoppingGuest,
            "Reaping the old guest.".to_owned(),
        ));
        assert!(manager.pause(old, "Reaping the old guest.".to_owned()));
        assert!(manager.note_stopped(old));
        let fresh = manager
            .begin_boot(old.epoch, "f00d".to_owned(), false, "normal".to_owned())
            .unwrap();
        assert_ne!(fresh.incarnation, old.incarnation);
        assert!(!manager.advance_lifecycle_operation(
            operation_id,
            old.epoch,
            None,
            VmLifecyclePhase::WaitingForSlot,
            "unfenced progress".to_owned(),
        ));
        assert!(manager.advance_lifecycle_operation(
            operation_id,
            old.epoch,
            Some(fresh.incarnation),
            VmLifecyclePhase::WaitingForSlot,
            "Waiting for a slot for the fresh guest.".to_owned(),
        ));
        assert!(!manager.advance_lifecycle_for_authority(
            old,
            VmLifecyclePhase::StartingGuest,
            "late old-guest progress".to_owned(),
        ));
        assert!(manager.advance_lifecycle_for_authority(
            fresh,
            VmLifecyclePhase::StartingGuest,
            "Starting the fresh guest.".to_owned(),
        ));
        let operation = manager.latest_lifecycle_operation().unwrap();
        assert_eq!(operation.incarnation, Some(fresh.incarnation));
        assert_eq!(operation.phase, VmLifecyclePhase::StartingGuest);
    }
}

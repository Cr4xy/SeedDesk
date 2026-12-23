use super::*;
use crate::desktop_protocol::{
    event_pointer, is_input_event, write_event_facts, ComposedOutputs, DesktopActivity,
    DesktopChanges, PersistentWriteId, WireRequest, WireResponse, MAX_PERSISTENT_STATE_BYTES,
};
use std::os::fd::{AsFd, BorrowedFd};

/// Must stay well below the service watchdog interval because reload blocks the event loop.
const GENERATION_STOP_TIMEOUT: Duration = Duration::from_millis(250);
/// Exact wire version checked by all peers; bump only on message shape changes (additive commands
/// keep it, older peers decode strictly, `sudo make run` updates all peers together).
/// v4: activation token in `applications_replaced`; v5: repo app build-job keys; v6: scoped repo
/// previews/fence; v7: source repos in summaries.
pub(super) const GENERATION_CONTROL_VERSION: u32 = 7;
pub(super) const MAX_GENERATION_CONTROL_MESSAGE_BYTES: usize = 256 * 1024;
pub(super) const GENERATION_CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const MAX_GENERATION_CONTROL_CONNECTIONS: usize = 8;
/// Bounded below the 15s service watchdog ping interval while tolerating scheduling delays.
pub(super) const GENERATION_PROTOCOL_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum time given to an exchange when an expiring display-trial clock would otherwise starve it
/// and blame a healthy worker.
pub(super) const HELD_DEADLINE_FLOOR: Duration = Duration::from_secs(2);
/// The shortest gap the broker leaves between two credential checks, whatever
/// the desktop asks for.
pub(super) const MIN_AUTHENTICATION_INTERVAL: Duration = Duration::from_millis(250);
/// The longest a run of refused credential checks can make the next one wait.
pub(super) const MAX_AUTHENTICATION_COOLDOWN: Duration = Duration::from_secs(8);
/// The fallback for a standalone probe. Reload preparation supplies its own
/// absolute deadline, shared by all of its application and catalog probes.
pub(super) const BUILD_ID_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const X_WINDOW_MANAGER_NAMING_TIMEOUT: Duration = Duration::from_secs(1);
/// Bounds a hung X server that neither readies (<1s) nor dies at startup.
/// An X display is optional, so waiting longer would block the application from opening at all.
pub(super) const X_DISPLAY_READINESS_TIMEOUT: Duration = Duration::from_secs(10);
/// Delay before restarting an ended background half: short enough to recover crashes quickly,
/// long enough to throttle a broken half instead of tight-looping.
pub(super) const BACKGROUND_HALF_RESTART_DELAY: Duration = Duration::from_secs(5);
/// How long a background half has to have stood for its ending to count as
/// something that went wrong later rather than a program which cannot run
/// here at all.
pub(super) const BACKGROUND_HALF_SETTLED: Duration = Duration::from_secs(30);
/// Consecutive immediate exits allowed before stopping restarts of a background half;
/// a half that never stayed up will not succeed on attempt 6.
pub(super) const MAX_BRIEF_BACKGROUND_HALF_ENDINGS: u32 = 5;
pub(super) const MAX_BUILD_ID_OUTPUT_BYTES: usize = 4096;
/// Bounds off-loop snapshot copy/hash/probe on one worker so disk contention cannot stall the
/// compositor or watchdog,
/// leaving headroom inside the 30s client IO timeout for the swap that follows.
pub(super) const MAX_GENERATION_SNAPSHOT_DURATION: Duration = Duration::from_secs(20);
pub(super) const MAX_RELOAD_TRANSACTION_DURATION: Duration = Duration::from_secs(2);
pub(super) const TERMINATED_CHILD_REAP_TIMEOUT: Duration = Duration::from_millis(50);
pub(super) const CONTROL_RELOAD_PENDING: u8 = 0;
pub(super) const CONTROL_RELOAD_STARTED: u8 = 1;
pub(super) const CONTROL_RELOAD_CANCELLED: u8 = 2;
pub(super) const CONTROL_RELOAD_FINISHED: u8 = 3;

/// A broker operation's own deadline: its reload preparation, probes and
/// snapshots are bounded against a disk, a probed program or a generation that
/// stops answering, never against a machine that is merely slow.
pub(super) const OPERATION_DEADLINE: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.operation_deadline");
/// Every exchange with the desktop generation waits on this watchdog, and so
/// does a display trial's held deadline the exchange is given.
pub(in crate::compositor) const GENERATION_RESPONSE: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.generation_response");

#[derive(Clone, Copy, Debug)]
pub(super) struct OperationDeadline {
    expires_at: Instant,
    description: &'static str,
}

impl OperationDeadline {
    pub(super) fn after(timeout: Duration, description: &'static str) -> Self {
        Self {
            expires_at: OPERATION_DEADLINE.deadline(timeout),
            description,
        }
    }

    pub(super) fn check(&self, operation: &str) -> Result<()> {
        if self.expired() {
            bail!("{operation} exceeded the {} deadline", self.description);
        }
        Ok(())
    }
    pub(super) fn expired(&self) -> bool {
        OPERATION_DEADLINE.expired(self.expires_at)
    }

    pub(super) fn remaining(&self) -> Duration {
        OPERATION_DEADLINE.remaining(self.expires_at)
    }

    pub(super) fn bound(&self) -> crate::clock::Until {
        OPERATION_DEADLINE.until(self.expires_at)
    }
}

pub(super) fn begin_generation_reload_transaction(
    session: &ApplicationSession,
) -> Result<OperationDeadline> {
    let watchdog_half_interval = service_watchdog_interval(session)
        .context("managed watchdog interval is unavailable during generation reload")?;
    let budget = watchdog_half_interval.min(MAX_RELOAD_TRANSACTION_DURATION);
    if budget < Duration::from_millis(100) {
        bail!("managed watchdog interval is too short for a safe generation reload transaction");
    }
    notify_service_watchdog(session).context("refresh watchdog before generation reload")?;
    Ok(OperationDeadline::after(
        budget,
        "generation reload transaction",
    ))
}

pub(super) fn refresh_generation_reload_commit_watchdog(
    session: &ApplicationSession,
) -> Result<()> {
    notify_service_watchdog(session).context("refresh watchdog before generation reload commit")
}

/// Half the service manager's watchdog interval, the most one transaction the
/// loop does not turn during may take. A headless test session has no service
/// manager, and its harness states the interval the managed service is given.
fn service_watchdog_interval(session: &ApplicationSession) -> Option<Duration> {
    #[cfg(test)]
    if let Some(harness) = &session.harness {
        return Some(harness.service_watchdog_interval());
    }
    let _ = session;
    diagnostics::watchdog_interval()
}

fn notify_service_watchdog(session: &ApplicationSession) -> io::Result<()> {
    #[cfg(test)]
    if let Some(harness) = &session.harness {
        harness.service_watchdog_pinged();
        return Ok(());
    }
    let _ = session;
    diagnostics::notify_systemd("WATCHDOG=1")
}

/// Margin past the second crossing so NTP slew between monotonic and wall clocks does not wake in
/// the previous second.
pub(super) const WALL_SECOND_TICK_MARGIN: Duration = Duration::from_millis(1);

/// Time from one wall-clock reading until the tick that shows the next whole
/// second, landing just inside that second rather than on its edge. A wall
/// clock that steps under the timer is re-aligned by the very next tick.
pub(super) fn duration_until_next_wall_second(now: SystemTime) -> Duration {
    now.duration_since(UNIX_EPOCH)
        .map_or(Duration::from_secs(1), |since_epoch| {
            Duration::from_nanos(u64::from(1_000_000_000 - since_epoch.subsec_nanos()))
                + WALL_SECOND_TICK_MARGIN
        })
}

/// Caller reads `now` before calling so the monotonic instant is later and never falls before the
/// crossing;
/// avoids measuring after tick work, which could cross the boundary and skip a second.
pub(super) fn next_wall_second_deadline(now: SystemTime) -> Instant {
    crate::clock::behaviour() + duration_until_next_wall_second(now)
}

/// Returns `None` for pre-1970 clocks so no fake time is shown while ticks continue.
/// Uses the tick's `SystemTime` instead of `time()`, whose coarse kernel clock lags by up to one
/// tick and can report the prior second.
pub(super) fn epoch_seconds(now: SystemTime) -> Option<libc::time_t> {
    libc::time_t::try_from(now.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

pub(super) fn wall_clock_time_at(now: SystemTime) -> Option<WallClockTime> {
    let seconds = epoch_seconds(now)?;
    // The system timezone may have changed since startup; the conversion
    // reloads it on every call.
    let tm = crate::clock::local_time(seconds)?;
    wall_clock_time_from_tm(&tm)
}

pub(super) fn wall_clock_time_from_tm(tm: &libc::tm) -> Option<WallClockTime> {
    Some(WallClockTime {
        year: tm.tm_year.checked_add(1900)?,
        month: u8::try_from(tm.tm_mon.checked_add(1)?).ok()?,
        day: u8::try_from(tm.tm_mday).ok()?,
        hour: u8::try_from(tm.tm_hour).ok()?,
        minute: u8::try_from(tm.tm_min).ok()?,
        second: u8::try_from(tm.tm_sec).ok()?,
    })
}

pub(super) fn contains_permission_denied(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|source| source.kind() == io::ErrorKind::PermissionDenied)
    })
}

pub(super) fn drm_error_is_permission_denied(error: &DrmError) -> bool {
    matches!(error, DrmError::Access(access) if access.source.kind() == io::ErrorKind::PermissionDenied)
}

pub(super) fn is_expected_vt_release_access_loss(
    permission_denied: bool,
    release_proven: bool,
    active_vt: Option<i32>,
) -> bool {
    permission_denied && (release_proven || active_vt.is_some_and(|vt| vt != compositor_vt()))
}

/// Schema mismatch is treated as unreadable rather than a fatal error:
/// the session falls back to an unconfigured desktop layout and empty generation state.
pub(super) const DESKTOP_STORE_SCHEMA: u32 = 2;
/// Upper read bound for the desktop store: display count plus `MAX_PERSISTENT_STATE_BYTES` fit
/// below 1 MiB,
/// so anything larger was not written by this broker.
const MAX_DESKTOP_STORE_BYTES: u64 = 1024 * 1024;

/// Two independent owners share this store without reading each other's part:
/// the broker persists hardware display configuration, while `generation` holds opaque generation
/// state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DesktopStoreContents {
    pub(super) schema: u32,
    /// Last confirmed configuration by display name; entries are added or replaced but never
    /// dropped when unplugged
    /// so disconnected monitors retain their arrangement.
    pub(super) displays: Vec<DisplayConfiguration>,
    pub(super) generation: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum DesktopStoreLoad {
    Missing,
    Loaded(DesktopStoreContents),
    Unreadable(String),
}
impl DesktopStoreLoad {
    pub(super) fn into_contents(self) -> DesktopStoreContents {
        match self {
            Self::Loaded(contents) => contents,
            Self::Missing | Self::Unreadable(_) => DesktopStoreContents {
                schema: DESKTOP_STORE_SCHEMA,
                ..DesktopStoreContents::default()
            },
        }
    }
}
const UNREADABLE_SAVE: &str =
    "Saved desktop settings could not be read, so this change is not saved.";
pub(super) const DESKTOP_LOAD_ERROR_PREFIX: &str = "Saved desktop settings could not be read. ";

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum StoreWritePhase {
    BeforeInstall,
    Installed,
}

#[derive(Debug)]
pub(super) struct DesktopStore {
    pub(super) path: PathBuf,
    pub(super) contents: DesktopStoreContents,
    pub(super) writer: std::sync::OnceLock<DesktopStoreWriter>,
    pub(super) load: DesktopStoreLoad,
    pub(super) touched_displays: std::collections::BTreeSet<String>,
    pub(super) load_notice_pending: bool,
    /// The session choices at the first unreadability notice, before any edits.
    pub(super) recovery_notice_base: Option<serde_json::Value>,
    pub(super) pending_read: Option<std::sync::mpsc::Receiver<DesktopStoreLoad>>,
    pub(super) pending_recovery: Option<DesktopStoreLoad>,
}

/// Wakes the session loop when the preferences writer reports a save, which
/// the loop takes in at its next turn ([`DesktopStore::saved`]). Only the
/// session's own loop installs one; the headless harness turns by itself.
static SAVED_WAKE: std::sync::OnceLock<smithay::reexports::calloop::ping::Ping> =
    std::sync::OnceLock::new();

pub(super) fn wake_loop_when_saved(ping: smithay::reexports::calloop::ping::Ping) {
    let _ = SAVED_WAKE.set(ping);
}

fn saved_wake() {
    if let Some(ping) = SAVED_WAKE.get() {
        ping.ping();
    }
}

/// The actual writer's result, rather than a comparison with current settings.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct DesktopStoreResult {
    pub(super) request: Option<PersistentWriteId>,
    pub(super) state: serde_json::Value,
    pub(super) error: Option<String>,
}

// A pending reservation already owns its maximum bounded error/envelope.
// The same slot survives queueing, completion and generation replacement.
const MAX_TAGGED_RESULTS: usize = 32;
const MAX_TAGGED_ERROR_CHARS: usize = 512;
const TAGGED_RESULT_OVERHEAD: usize = MAX_TAGGED_ERROR_CHARS * 6 + 256;
const MAX_TAGGED_RESULT_BYTES: usize = MAX_PERSISTENT_STATE_BYTES + TAGGED_RESULT_OVERHEAD;
const MAX_TAGGED_OUTBOX_BYTES: usize = MAX_TAGGED_RESULTS * MAX_TAGGED_RESULT_BYTES;

#[derive(Debug)]
struct TaggedResultSlot {
    request: PersistentWriteId,
    pending_state: Option<serde_json::Value>,
    reserved_bytes: usize,
    ready: Option<DesktopStoreResult>,
}

#[derive(Debug)]
struct TaggedReplacement {
    delivered: PersistentWriteId,
    next: TaggedResultSlot,
}

#[derive(Debug, Default)]
struct TaggedResultOutbox {
    slots: Vec<TaggedResultSlot>,
    ready: Vec<PersistentWriteId>,
    reserved_bytes: usize,
    replacement: Option<TaggedReplacement>,
}

impl TaggedResultOutbox {
    fn new_slot(
        &self,
        request: PersistentWriteId,
        state: &serde_json::Value,
    ) -> Result<TaggedResultSlot> {
        if self.slots.iter().any(|slot| slot.request == request)
            || self
                .replacement
                .as_ref()
                .is_some_and(|held| held.next.request == request)
        {
            bail!("the tagged preference request already owns result custody");
        }
        let encoded = serde_json::to_vec(state).context("measure tagged preference result")?;
        if encoded.len() > MAX_PERSISTENT_STATE_BYTES {
            bail!("the tagged preference snapshot exceeds the protocol size limit");
        }
        Ok(TaggedResultSlot {
            request,
            pending_state: Some(state.clone()),
            reserved_bytes: encoded.len() + TAGGED_RESULT_OVERHEAD,
            ready: None,
        })
    }

    fn reserve(&mut self, request: PersistentWriteId, state: &serde_json::Value) -> Result<()> {
        let slot = self.new_slot(request, state)?;
        if self.slots.len() >= MAX_TAGGED_RESULTS
            || self.reserved_bytes + slot.reserved_bytes > MAX_TAGGED_OUTBOX_BYTES
        {
            bail!("tagged preference result custody is full");
        }
        self.reserved_bytes += slot.reserved_bytes;
        self.slots.push(slot);
        Ok(())
    }

    fn require_ready(&self, result: &DesktopStoreResult) -> Result<usize> {
        let request = result
            .request
            .context("untagged result has no adoption acknowledgment")?;
        let index = self
            .slots
            .iter()
            .position(|slot| slot.request == request)
            .context("tagged preference acknowledgment has no retained result")?;
        if self.slots[index].ready.as_ref() != Some(result) {
            bail!("tagged preference acknowledgment does not name its exact completed result");
        }
        Ok(index)
    }

    fn prepare_replacement(
        &mut self,
        delivered: &DesktopStoreResult,
        request: PersistentWriteId,
        state: &serde_json::Value,
    ) -> Result<()> {
        let index = self.require_ready(delivered)?;
        if self.replacement.is_some() {
            bail!("another tagged result replacement is already being prepared");
        }
        let next = self.new_slot(request, state)?;
        let bytes = self.reserved_bytes - self.slots[index].reserved_bytes + next.reserved_bytes;
        if bytes > MAX_TAGGED_OUTBOX_BYTES {
            bail!("replacement tagged preference custody exceeds its byte bound");
        }
        // Exactly one additional slot of at most MAX_TAGGED_RESULT_BYTES may
        // be staged. The old completed result remains immutable and owned.
        self.replacement = Some(TaggedReplacement {
            delivered: delivered.request.expect("the delivered result is tagged"),
            next,
        });
        Ok(())
    }

    fn commit_replacement(
        &mut self,
        delivered: &DesktopStoreResult,
        request: PersistentWriteId,
    ) -> Result<()> {
        let index = self.require_ready(delivered)?;
        let held = self
            .replacement
            .as_ref()
            .context("there is no prepared tagged replacement")?;
        if held.delivered != delivered.request.expect("tagged delivery")
            || held.next.request != request
        {
            bail!("tagged replacement does not own this delivered result");
        }
        let bytes =
            self.reserved_bytes - self.slots[index].reserved_bytes + held.next.reserved_bytes;
        if bytes > MAX_TAGGED_OUTBOX_BYTES {
            bail!("prepared tagged replacement lost its bounded custody");
        }
        let held = self
            .replacement
            .take()
            .expect("the replacement was validated");
        self.slots.remove(index);
        self.ready.retain(|item| *item != held.delivered);
        self.reserved_bytes = bytes;
        self.slots.push(held.next);
        Ok(())
    }

    fn abandon_replacement(&mut self, request: PersistentWriteId) {
        if self
            .replacement
            .as_ref()
            .is_some_and(|held| held.next.request == request)
        {
            self.replacement = None;
        }
    }

    fn abandon_pending(&mut self, request: PersistentWriteId) {
        if let Some(index) = self
            .slots
            .iter()
            .position(|slot| slot.request == request && slot.ready.is_none())
        {
            let removed = self.slots.remove(index);
            self.reserved_bytes -= removed.reserved_bytes;
        }
    }

    fn require_pending(&self, request: PersistentWriteId, state: &serde_json::Value) -> Result<()> {
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.request == request)
            .context("tagged preference write has no reserved result custody")?;
        if slot.ready.is_some() || slot.pending_state.as_ref() != Some(state) {
            bail!("tagged preference write does not match its pending result custody");
        }
        Ok(())
    }

    fn complete(&mut self, mut result: DesktopStoreResult) -> Result<bool> {
        let request = result
            .request
            .context("untagged result cannot enter the tagged outbox")?;
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.request == request)
            .context("tagged preference result has no reserved custody")?;
        if let Some(error) = &mut result.error {
            *error = error.chars().take(MAX_TAGGED_ERROR_CHARS).collect();
        }
        if let Some(ready) = &slot.ready {
            if ready != &result {
                bail!("tagged preference result changed after completion");
            }
            return Ok(false);
        }
        if slot.pending_state.as_ref() != Some(&result.state) {
            bail!("tagged preference result changed its reserved snapshot");
        }
        // Custody retains one snapshot, moving from its pending reservation
        // to the immutable result without keeping another full copy beside it.
        slot.pending_state = None;
        slot.ready = Some(result);
        self.ready.push(request);
        Ok(true)
    }

    fn deliveries(&self) -> Vec<DesktopStoreResult> {
        self.ready
            .iter()
            .map(|request| {
                self.slots
                    .iter()
                    .find(|slot| slot.request == *request)
                    .and_then(|slot| slot.ready.clone())
                    .expect("ready tagged result retains its custody")
            })
            .collect()
    }

    fn acknowledge(&mut self, result: &DesktopStoreResult) -> Result<()> {
        let index = self.require_ready(result)?;
        let request = result.request.expect("the acknowledged result is tagged");
        if self
            .replacement
            .as_ref()
            .is_some_and(|held| held.delivered == request)
        {
            bail!("conditional replacement custody cannot be acknowledged early");
        }
        let removed = self.slots.remove(index);
        self.reserved_bytes -= removed.reserved_bytes;
        self.ready.retain(|item| *item != request);
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum PreferenceWriteTrigger {
    Changed,
    Explicit(Option<PersistentWriteId>),
}

/// Prepared before adoption; consumed by the existing write or its action.
/// No identity is inserted into the preferences themselves.
pub(super) struct PreparedPreferenceWrite {
    request: Option<PersistentWriteId>,
    expected: Option<serde_json::Value>,
    adopted: bool,
    consumed: bool,
    reserved: bool,
    custody: Option<std::sync::Arc<std::sync::Mutex<TaggedResultOutbox>>>,
    delivery: Option<DesktopStoreResult>,
    replacement: bool,
    recovery: Option<bool>,
}

impl PreparedPreferenceWrite {
    pub(super) fn untagged() -> Self {
        Self {
            request: None,
            expected: None,
            adopted: false,
            consumed: false,
            reserved: false,
            custody: None,
            delivery: None,
            replacement: false,
            recovery: None,
        }
    }

    pub(super) fn prepare(action: &DesktopAction, state: &serde_json::Value) -> Result<Self> {
        let actions = match action {
            DesktopAction::Batch { actions } => {
                if actions.len() > MAX_DESKTOP_ACTIONS
                    || actions
                        .iter()
                        .any(|action| matches!(action, DesktopAction::Batch { .. }))
                {
                    bail!("generation returned an oversized or nested action batch");
                }
                actions.as_slice()
            }
            action => std::slice::from_ref(action),
        };
        let mut writes = 0;
        let mut prepared = Self::untagged();
        for action in actions {
            if let DesktopAction::FinishPersistentStateRead { accepted } = action {
                ensure!(
                    prepared.recovery.replace(*accepted).is_none(),
                    "more than one preference recovery decision"
                );
            }
            if let DesktopAction::SavePersistentState { request } = action {
                writes += 1;
                if let Some(request) = request {
                    if prepared.request.replace(*request).is_some() {
                        bail!("generation returned more than one tagged preference write");
                    }
                }
            }
        }
        if prepared.recovery.is_some() {
            ensure!(
                prepared.request.is_none() && writes <= 1,
                "preference recovery cannot share other explicit saves"
            );
        }
        if prepared.request.is_some() {
            if writes != 1 {
                bail!("a tagged preference write cannot share another explicit save");
            }
            prepared.expected = Some(state.clone());
        }
        Ok(prepared)
    }

    pub(super) fn commit_recovery(
        &mut self,
        store: &mut DesktopStore,
        generation: &serde_json::Value,
    ) {
        if let Some(accepted) = self.recovery {
            if let Some(load) = store.pending_recovery.take() {
                if accepted {
                    store.recover(load);
                    store.contents.generation.clone_from(generation);
                } else {
                    store.load = DesktopStoreLoad::Unreadable("The file is damaged.".into());
                }
            }
        }
    }

    pub(super) fn reserve(&mut self, store: &DesktopStore) -> Result<()> {
        self.reserve_for_delivery(store, None)
    }

    pub(super) fn reserve_for_delivery(
        &mut self,
        store: &DesktopStore,
        delivery: Option<&DesktopStoreResult>,
    ) -> Result<()> {
        if self.reserved || self.delivery.is_some() {
            bail!("preference response already reserved its result custody");
        }
        if self.request.is_none() && delivery.is_none() {
            return Ok(());
        }
        let custody = store.writer().outbox.clone();
        let mut outbox = custody.lock().expect("tagged preference outbox");
        match (self.request, delivery) {
            (Some(request), Some(delivered)) => {
                outbox.prepare_replacement(
                    delivered,
                    request,
                    self.expected
                        .as_ref()
                        .expect("prepared preference snapshot"),
                )?;
                self.replacement = true;
                self.reserved = true;
            }
            (Some(request), None) => {
                outbox.reserve(
                    request,
                    self.expected
                        .as_ref()
                        .expect("prepared preference snapshot"),
                )?;
                self.reserved = true;
            }
            (None, Some(delivered)) => {
                outbox.require_ready(delivered)?;
            }
            (None, None) => unreachable!("a response without custody returned above"),
        }
        drop(outbox);
        self.custody = Some(custody);
        self.delivery = delivery.cloned();
        Ok(())
    }

    pub(super) fn adopted(&mut self, store: &DesktopStore, allowed: bool) {
        assert!(
            self.request.is_none() || self.reserved,
            "adoption requires result custody"
        );
        if let Some(custody) = &self.custody {
            assert!(
                std::sync::Arc::ptr_eq(custody, &store.writer().outbox),
                "adoption cannot transfer result custody to another broker store"
            );
        }
        if let Some(delivered) = self.delivery.take() {
            let mut outbox = store
                .writer()
                .outbox
                .lock()
                .expect("tagged preference outbox");
            if self.replacement {
                outbox
                    .commit_replacement(&delivered, self.request.expect("replacement request"))
                    .expect("actual adoption commits its exact reserved replacement");
                self.replacement = false;
            } else {
                outbox
                    .acknowledge(&delivered)
                    .expect("actual adoption acknowledges its exact result");
            }
        }
        self.adopted = true;
        if !allowed {
            self.reject(
                store,
                "Finish the display change, then try saving these preferences again.",
            );
        }
    }

    pub(super) fn reject(&mut self, store: &DesktopStore, reason: &str) {
        if self.consumed {
            return;
        }
        let Some(request) = self.request else {
            return;
        };
        assert!(self.reserved, "tagged refusal requires result custody");
        self.consumed = true;
        if self.replacement && !self.adopted {
            self.custody
                .as_ref()
                .expect("replacement custody")
                .lock()
                .expect("tagged preference outbox")
                .abandon_replacement(request);
            self.replacement = false;
            self.delivery = None;
            return;
        }
        store.reject_write(
            request,
            self.expected
                .as_ref()
                .expect("prepared preference snapshot"),
            reason,
        );
    }

    pub(super) fn save(
        &mut self,
        store: &DesktopStore,
        trigger: PreferenceWriteTrigger,
        allowed: bool,
    ) -> Result<()> {
        if self.request.is_some() && !self.reserved {
            bail!("tagged preference write requires pre-adoption result custody");
        }
        if !allowed {
            self.reject(
                store,
                "Finish the display change, then try saving these preferences again.",
            );
            bail!("preferences are frozen during the display transaction");
        }
        let request = match trigger {
            PreferenceWriteTrigger::Changed => {
                if self.request.is_some() && self.consumed {
                    bail!("tagged preference write was already consumed");
                }
                self.request
            }
            PreferenceWriteTrigger::Explicit(None) => {
                if self.recovery != Some(true) {
                    return store.save_later();
                }
                None
            }
            PreferenceWriteTrigger::Explicit(Some(request)) => {
                if self.request != Some(request) {
                    store.reject_write(
                        request,
                        &store.contents.generation,
                        "These preferences could not be saved. Try the change again.",
                    );
                    bail!("preference write has no matching prepared response");
                }
                if self.consumed {
                    return Ok(());
                }
                Some(request)
            }
        };
        if request.is_some() {
            if !self.adopted
                || !allowed
                || self.expected.as_ref() != Some(&store.contents.generation)
            {
                let reason = "These preferences could not be submitted for saving. \
                    Finish the current desktop operation, then try the change again.";
                self.reject(store, reason);
                bail!("tagged preference snapshot was not admitted for persistence");
            }
            self.consumed = true;
        }
        if self.recovery == Some(true) && self.consumed {
            return Ok(());
        }
        if self.recovery == Some(true) {
            self.consumed = true;
        }
        store.save_later_for(request)
    }
}

impl Drop for PreparedPreferenceWrite {
    fn drop(&mut self) {
        if self.adopted || self.consumed {
            return;
        }
        if let (Some(request), Some(custody)) = (self.request, &self.custody) {
            let mut outbox = custody.lock().expect("tagged preference outbox");
            if self.replacement {
                outbox.abandon_replacement(request);
            } else {
                outbox.abandon_pending(request);
            }
        }
    }
}

impl DesktopStore {
    pub(super) fn from_environment() -> Result<Self> {
        let path = required_absolute_path("SEEDDESK_DESKTOP_STATE")?;
        let directory = path
            .parent()
            .context("managed desktop store path has no parent directory")?;
        crate::runtime_trust::verify_desktop_entry(
            directory,
            crate::runtime_trust::RuntimeEntry::Directory,
        )
        .context("verify the managed desktop store directory")?;
        let load = read_desktop_store(&path);
        let contents = load.clone().into_contents();
        info!(
            event = "desktop_store_loaded",
            path = %path.display(),
            displays = contents.displays.len(),
            generation_state = !contents.generation.is_null()
        );
        Ok(Self::from_load(path, load))
    }

    pub(super) fn from_load(path: PathBuf, load: DesktopStoreLoad) -> Self {
        Self {
            path,
            contents: load.clone().into_contents(),
            load_notice_pending: matches!(load, DesktopStoreLoad::Unreadable(_)),
            load,
            touched_displays: Default::default(),
            pending_read: None,
            pending_recovery: None,
            recovery_notice_base: None,
            writer: std::sync::OnceLock::new(),
        }
    }
    fn writable(&self) -> Result<()> {
        ensure!(
            !matches!(self.load, DesktopStoreLoad::Unreadable(_)),
            UNREADABLE_SAVE
        );
        Ok(())
    }
    pub(super) fn generation_restored(&mut self) {
        // A dead worker cannot validate the staged result. A fresh Retry must
        // reread the file, retaining its original unreadability and session base.
        self.pending_recovery = None;
        self.load_notice_pending = matches!(self.load, DesktopStoreLoad::Unreadable(_));
    }

    pub(super) fn take_load_notice(
        &mut self,
        current: &serde_json::Value,
    ) -> Option<DesktopStoreResult> {
        if !self.load_notice_pending || self.pending_recovery.is_some() {
            return None;
        }
        self.load_notice_pending = false;
        let DesktopStoreLoad::Unreadable(reason) = &self.load else {
            return None;
        };
        let base = self
            .recovery_notice_base
            .get_or_insert_with(|| current.clone());
        Some(DesktopStoreResult {
            request: None,
            state: base.clone(),
            error: Some(format!("{DESKTOP_LOAD_ERROR_PREFIX}{reason}")),
        })
    }

    pub(super) fn retry_read(&mut self, written: impl FnOnce() + Send + 'static) -> Result<()> {
        if !matches!(self.load, DesktopStoreLoad::Unreadable(_))
            || self.pending_read.is_some()
            || self.pending_recovery.is_some()
        {
            return Ok(());
        }
        let (reply, receipt) = std::sync::mpsc::channel();
        self.writer()
            .sender
            .as_ref()
            .context("desktop settings reader is unavailable")?
            .try_send(DesktopStoreOperation::Read {
                reply,
                written: Box::new(written),
            })
            .map_err(|error| anyhow!("queue desktop settings reread: {error}"))?;
        self.pending_read = Some(receipt);
        Ok(())
    }
    pub(super) fn completed_read(&mut self) -> Option<DesktopStoreLoad> {
        let receiver = self.pending_read.as_ref()?;
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pending_read = None;
                warn!(
                    event = "desktop_settings_reader_failed",
                    "the settings reader stopped without an answer"
                );
                return None;
            }
        };
        self.pending_read = None;
        Some(result)
    }
    pub(super) fn stage_recovery(&mut self, load: DesktopStoreLoad) -> Option<serde_json::Value> {
        if !matches!(self.load, DesktopStoreLoad::Unreadable(_)) || self.pending_recovery.is_some()
        {
            return None;
        }
        let generation = match &load {
            DesktopStoreLoad::Loaded(contents) => Some(contents.generation.clone()),
            _ => None,
        };
        self.pending_recovery = Some(load);
        generation
    }
    pub(super) fn recover(&mut self, load: DesktopStoreLoad) -> Option<serde_json::Value> {
        let generation = if let DesktopStoreLoad::Loaded(contents) = &load {
            let mut displays = contents.displays.clone();
            for mine in &self.contents.displays {
                if !self.touched_displays.contains(&mine.name) {
                    continue;
                }
                if let Some(old) = displays.iter_mut().find(|old| old.name == mine.name) {
                    *old = mine.clone();
                } else {
                    displays.push(mine.clone());
                }
            }
            self.contents.displays = displays;
            Some(contents.generation.clone())
        } else {
            None
        };
        self.load = load;
        self.recovery_notice_base = None;
        self.load_notice_pending = false;
        generation
    }

    pub(super) fn display(&self, name: &str) -> Option<&DisplayConfiguration> {
        self.contents
            .displays
            .iter()
            .find(|display| display.name == name)
    }

    pub(super) fn record_displays(&mut self, requested: &[DisplayConfiguration]) {
        for display in requested {
            self.touched_displays.insert(display.name.clone());
            match self
                .contents
                .displays
                .iter_mut()
                .find(|stored| stored.name == display.name)
            {
                Some(stored) => *stored = display.clone(),
                None => self.contents.displays.push(display.clone()),
            }
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn observe_writes(&self, observe: impl Fn() + Send + 'static) {
        self.writer
            .set(DesktopStoreWriter::start_using(
                self.path.clone(),
                move |path, contents| {
                    observe();
                    Self::write_contents(path, contents)
                },
            ))
            .expect("the writer observer is installed before a read or write");
    }

    /// Inject failure around real file installation on this same serial writer.
    /// The test supplies causal channels if it needs to hold a phase; no other
    /// executor or receipt path substitutes for the production transaction.
    #[cfg(test)]
    pub(in crate::compositor) fn test_write_hook(
        &self,
        mut hook: impl FnMut(&Path, &DesktopStoreContents, StoreWritePhase) -> Result<()>
            + Send
            + 'static,
    ) {
        self.writer
            .set(DesktopStoreWriter::start_using(
                self.path.clone(),
                move |path, contents| {
                    hook(path, contents, StoreWritePhase::BeforeInstall)?;
                    Self::write_contents(path, contents)?;
                    hook(path, contents, StoreWritePhase::Installed)
                },
            ))
            .expect("the writer test hook is installed before its first use");
    }

    fn writer(&self) -> &DesktopStoreWriter {
        self.writer
            .get_or_init(|| DesktopStoreWriter::start(self.path.clone()))
    }

    /// Saves the whole store and waits for its exact receipt. Every path
    /// uses one writer, so an older asynchronous save cannot overwrite it
    /// later.
    #[cfg(test)]
    pub(super) fn save(&self) -> Result<()> {
        let pending = self.save_with_receipt(|| {})?;
        pending
            .receipt
            .recv()
            .context("await desktop preferences write")?
            .map_err(anyhow::Error::msg)
    }

    /// Writes asynchronously and returns a receipt so display Keep avoids blocking the loop (a
    /// starved disk flush exceeded the service watchdog turn budget and killed the broker).
    /// `written` runs on the writer once ready to wake the loop.
    pub(super) fn save_with_receipt(
        &self,
        written: impl FnOnce() + Send + 'static,
    ) -> Result<PendingSave> {
        self.writable()?;
        let (reply, receipt) = std::sync::mpsc::channel();
        self.writer().send(
            self.contents.clone(),
            None,
            Some(SaveReceipt {
                reply,
                written: Box::new(written),
            }),
        )?;
        Ok(PendingSave { receipt })
    }

    pub(super) fn save_later(&self) -> Result<()> {
        self.save_later_for(None)
    }

    fn save_later_for(&self, request: Option<PersistentWriteId>) -> Result<()> {
        let result = self
            .writable()
            .and_then(|()| self.writer().send(self.contents.clone(), request, None));
        if let Err(error) = &result {
            let _ = self.writer().failures.send(DesktopStoreResult {
                request,
                state: self.contents.generation.clone(),
                error: Some(error.to_string()),
            });
        }
        result
    }

    fn reject_write(&self, request: PersistentWriteId, state: &serde_json::Value, reason: &str) {
        let _ = self.writer().failures.send(DesktopStoreResult {
            request: Some(request),
            state: state.clone(),
            error: Some(reason.to_owned()),
        });
        saved_wake();
    }

    pub(super) fn saved(&self) -> Vec<DesktopStoreResult> {
        let Some(writer) = self.writer.get() else {
            return Vec::new();
        };
        let incoming = writer
            .results
            .lock()
            .expect("desktop store result receiver")
            .try_iter()
            .collect::<Vec<_>>();
        let mut outbox = writer.outbox.lock().expect("tagged preference outbox");
        let mut deliveries = outbox.deliveries();
        for result in incoming {
            if result.request.is_none() {
                deliveries.push(result);
                continue;
            }
            match outbox.complete(result.clone()) {
                Ok(true) => {
                    let request = result.request.expect("the completed result is tagged");
                    deliveries.push(
                        outbox
                            .slots
                            .iter()
                            .find(|slot| slot.request == request)
                            .and_then(|slot| slot.ready.clone())
                            .expect("completed tagged result"),
                    );
                }
                Ok(false) => {}
                Err(error) => error!(event = "tagged_preference_result_invalid", %error),
            }
        }
        deliveries
    }

    #[cfg(test)]
    fn acknowledge_saved(&self, result: &DesktopStoreResult) -> Result<()> {
        self.writer()
            .outbox
            .lock()
            .expect("tagged preference outbox")
            .acknowledge(result)
    }

    /// Writes atomically via a temp file in the same protected desktop-owned directory
    /// so readers see either the whole old or new file and permissions are never widened.
    fn write_contents(path: &Path, contents: &DesktopStoreContents) -> Result<()> {
        let directory = path
            .parent()
            .context("desktop store path has no parent directory")?;
        let encoded = serde_json::to_vec(contents).context("encode the durable desktop store")?;
        let temporary = directory.join(format!(
            ".{}.{}",
            path.file_name()
                .and_then(OsStr::to_str)
                .unwrap_or("desktop"),
            Uuid::new_v4()
        ));
        let write = (|| -> Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)
                .with_context(|| format!("create desktop store file {}", temporary.display()))?;
            file.write_all(&encoded)
                .context("write the durable desktop store")?;
            file.sync_all()
                .context("flush the durable desktop store to disk")?;
            fs::rename(&temporary, path)
                .with_context(|| format!("install the durable desktop store at {}", path.display()))
        })();
        if write.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        write?;
        // The rename itself is what a later startup reads, so the directory
        // entry has to reach the disk too.
        File::open(directory)
            .and_then(|handle| handle.sync_all())
            .with_context(|| {
                format!(
                    "flush the desktop store directory {} to disk",
                    directory.display()
                )
            })
    }
}

#[derive(Debug)]
pub(super) struct DesktopStoreWriter {
    sender: Option<std::sync::mpsc::SyncSender<DesktopStoreOperation>>,
    results: std::sync::Mutex<std::sync::mpsc::Receiver<DesktopStoreResult>>,
    failures: std::sync::mpsc::Sender<DesktopStoreResult>,
    outbox: std::sync::Arc<std::sync::Mutex<TaggedResultOutbox>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
enum DesktopStoreOperation {
    Write(DesktopStoreWrite),
    Read {
        reply: std::sync::mpsc::Sender<DesktopStoreLoad>,
        written: Box<dyn FnOnce() + Send>,
    },
}
struct DesktopStoreWrite {
    contents: DesktopStoreContents,
    request: Option<PersistentWriteId>,
    reply: Option<SaveReceipt>,
}

struct SaveReceipt {
    reply: std::sync::mpsc::Sender<std::result::Result<(), String>>,
    written: Box<dyn FnOnce() + Send>,
}

pub(super) struct PendingSave {
    receipt: std::sync::mpsc::Receiver<std::result::Result<(), String>>,
}

impl PendingSave {
    pub(super) fn outcome(&self) -> Option<Result<()>> {
        match self.receipt.try_recv() {
            Ok(result) => Some(result.map_err(anyhow::Error::msg)),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "the desktop preferences writer stopped before it reported the save"
            ))),
        }
    }
}
impl DesktopStoreWriter {
    fn start(path: PathBuf) -> Self {
        Self::start_using(path, DesktopStore::write_contents)
    }

    fn start_using(
        path: PathBuf,
        mut write_contents: impl FnMut(&Path, &DesktopStoreContents) -> Result<()> + Send + 'static,
    ) -> Self {
        let (sender, requests) = std::sync::mpsc::sync_channel::<DesktopStoreOperation>(16);
        let (results, receiver) = std::sync::mpsc::channel();
        let failures = results.clone();
        let thread = std::thread::Builder::new()
            .name("desktop-store".to_owned())
            .spawn(move || {
                while let Ok(operation) = requests.recv() {
                    let write = match operation {
                        DesktopStoreOperation::Read { reply, written } => {
                            let _ = reply.send(read_desktop_store(&path));
                            written();
                            continue;
                        }
                        DesktopStoreOperation::Write(write) => write,
                    };
                    let result = write_contents(&path, &write.contents)
                        .map_err(|error| format!("{error:#}"));
                    if let Some(receipt) = write.reply {
                        let _ = receipt.reply.send(result);
                        (receipt.written)();
                    } else {
                        if let Err(error) = &result {
                            error!(
                                event = "desktop_store_write_failed",
                                error, "the session keeps this change; the next one may not see it"
                            );
                        }
                        let error = result.err().map(|_| {
                            "Preferences could not be saved. Check the available disk space, then try the change again.".to_owned()
                        });
                        let _ = results.send(DesktopStoreResult {
                            request: write.request,
                            state: write.contents.generation,
                            error,
                        });
                        saved_wake();
                    }
                }
            });
        let thread = match thread {
            Ok(thread) => Some(thread),
            Err(error) => {
                error!(
                    event = "desktop_store_writer_unavailable",
                    %error,
                    "preferences remain in this session; the writer could not start"
                );
                None
            }
        };
        Self {
            sender: thread.is_some().then_some(sender),
            results: std::sync::Mutex::new(receiver),
            failures,
            outbox: std::sync::Arc::new(std::sync::Mutex::new(TaggedResultOutbox::default())),
            thread,
        }
    }
    fn send(
        &self,
        contents: DesktopStoreContents,
        request: Option<PersistentWriteId>,
        reply: Option<SaveReceipt>,
    ) -> Result<()> {
        if let Some(request) = request {
            self.outbox
                .lock()
                .expect("tagged preference outbox")
                .require_pending(request, &contents.generation)?;
        }
        self.sender
            .as_ref()
            .context("Preferences cannot be saved. Restart SeedDesk, then try again.")?
            .try_send(DesktopStoreOperation::Write(DesktopStoreWrite {
                contents,
                request,
                reply,
            }))
            .map_err(|error| match error {
                std::sync::mpsc::TrySendError::Full(_) => {
                    anyhow::anyhow!("Preferences are being saved. Wait a moment and try again.")
                }
                std::sync::mpsc::TrySendError::Disconnected(_) => {
                    anyhow::anyhow!(
                        "Preferences cannot be saved. Restart SeedDesk, then try again."
                    )
                }
            })
    }
}
impl Drop for DesktopStoreWriter {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Missing is writable; any unreadable entry is preserved until an explicit
/// worker reread recovers it. A bounded read also catches growth after stat.
pub(super) fn read_desktop_store(path: &Path) -> DesktopStoreLoad {
    read_desktop_store_using(path, |path| {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_DESKTOP_STORE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}
fn read_desktop_store_using(
    path: &Path,
    read: impl FnOnce(&Path) -> io::Result<Vec<u8>>,
) -> DesktopStoreLoad {
    let open_error = |error: io::Error| {
        let text = error.to_string();
        let description = text.split(" (os error ").next().unwrap_or(&text);
        DesktopStoreLoad::Unreadable(format!("The file could not be opened: {description}."))
    };
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return DesktopStoreLoad::Missing,
        Err(error) => return open_error(error),
    };
    if !metadata.file_type().is_file() {
        return DesktopStoreLoad::Unreadable("The file is not a regular file.".into());
    }
    if metadata.len() > MAX_DESKTOP_STORE_BYTES {
        return DesktopStoreLoad::Unreadable(
            "The file is larger than SeedDesk ever writes.".into(),
        );
    }
    let bytes = match read(path) {
        Ok(bytes) => bytes,
        Err(error) => return open_error(error),
    };
    if bytes.len() as u64 > MAX_DESKTOP_STORE_BYTES {
        return DesktopStoreLoad::Unreadable(
            "The file is larger than SeedDesk ever writes.".into(),
        );
    }
    let value = match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(value) => value,
        Err(_) => return DesktopStoreLoad::Unreadable("The file is damaged.".into()),
    };
    if value
        .get("schema")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|schema| schema != u64::from(DESKTOP_STORE_SCHEMA))
    {
        return DesktopStoreLoad::Unreadable("The file was written by a newer SeedDesk.".into());
    }
    match serde_json::from_value::<DesktopStoreContents>(value) {
        Ok(contents) if contents.schema == DESKTOP_STORE_SCHEMA => {
            DesktopStoreLoad::Loaded(contents)
        }
        _ => DesktopStoreLoad::Unreadable("The file is damaged.".into()),
    }
}

#[derive(Debug)]
pub(super) struct GenerationCatalog {
    pub(super) directory: File,
    pub(super) canonical_ref: PathBuf,
    pub(super) control_socket: PathBuf,
    pub(super) snapshot_directory: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GenerationTarget {
    Canonical,
    Candidate(String),
}

pub(super) fn reload_target_can_replace(
    existing: &GenerationTarget,
    requested: &GenerationTarget,
) -> bool {
    !matches!(existing, GenerationTarget::Canonical)
        || matches!(requested, GenerationTarget::Canonical)
}

#[derive(Debug)]
pub(super) struct CandidateSnapshot {
    pub(super) candidate_id: String,
    pub(super) directory: PathBuf,
    pub(super) desktop: PathBuf,
    pub(super) renderer_executable: PathBuf,
    pub(super) applications: PathBuf,
    pub(super) renderer_build_id: Option<String>,
    pub(super) application_build_ids: BTreeMap<String, String>,
    /// How this candidate compares with the executables the active generation
    /// runs, measured on the snapshot worker; `None` until it was.
    pub(super) active_comparison: Option<ActiveArtifactComparison>,
}

/// Active desktop, renderer, and bundled app executables (`None` if absent from active registry).
/// Snapshot worker compares off-loop; the 2s reload transaction verifies the active generation
/// still matches before trusting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActiveArtifacts {
    pub(super) desktop: PathBuf,
    pub(super) renderer_executable: PathBuf,
    /// Bundled application ID to its artifact name and active executable.
    pub(super) bundled: BTreeMap<String, (String, Option<PathBuf>)>,
}

#[derive(Debug)]
pub(super) struct ActiveArtifactComparison {
    pub(super) active: ActiveArtifacts,
    pub(super) same: bool,
}

/// Must run on the snapshot worker, not in the 2s reload transaction (cold page caches can take
/// over 2s, and guessing could replace a kept desktop worker on an app-only candidate).
/// Uncarried or unregistered bundled artifacts count as `same = false`, not an error.
pub(super) fn compare_candidate_with_active(
    snapshot: &CandidateSnapshot,
    active: ActiveArtifacts,
    deadline: Option<&OperationDeadline>,
) -> Result<ActiveArtifactComparison> {
    let mut same = same_artifact_contents(&active.desktop, &snapshot.desktop, deadline)
        .context("compare the active desktop worker with the candidate's")?;
    if same {
        same = if active.renderer_executable.is_file() {
            same_artifact_contents(
                &active.renderer_executable,
                &snapshot.renderer_executable,
                deadline,
            )
            .context("compare the active render daemon with the candidate's")?
        } else {
            false
        };
    }
    for (id, (artifact, executable)) in &active.bundled {
        if !same {
            break;
        }
        let candidate = snapshot.applications.join(artifact);
        same = match executable {
            Some(executable) if candidate.is_file() => {
                same_artifact_contents(executable, &candidate, deadline).with_context(|| {
                    format!("compare the active application {id:?} with the candidate's")
                })?
            }
            _ => false,
        };
    }
    Ok(ActiveArtifactComparison { active, same })
}

/// Reads the build identity stamped into a candidate snapshot's render daemon
/// executable without running it.
pub(super) fn probe_generation_snapshot_renderer_build_id(
    snapshot: &CandidateSnapshot,
    session: &ApplicationSession,
    deadline: &OperationDeadline,
) -> Result<String> {
    executable_build_id(
        &snapshot.renderer_executable,
        RENDERER_BUNDLE_ENTRY,
        session,
        Some(deadline),
    )
}

#[derive(Default)]
struct CandidateCopyBudget {
    bytes: u64,
}

impl CandidateCopyBudget {
    fn add(&mut self, count: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(u64::try_from(count).expect("copy buffer count fits u64"))
            .context("generation bundle byte count overflow")?;
        if self.bytes > MAX_GENERATION_BUNDLE_BYTES {
            bail!(
                "generation bundle exceeds the {} byte aggregate limit",
                MAX_GENERATION_BUNDLE_BYTES
            );
        }
        Ok(())
    }
}

impl Drop for CandidateSnapshot {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700));
        let _ = fs::set_permissions(&self.applications, fs::Permissions::from_mode(0o700));
        if let Err(error) = fs::remove_dir_all(&self.directory) {
            warn!(
                event = "generation_snapshot_cleanup_failed",
                candidate_id = %self.candidate_id,
                path = %self.directory.display(),
                %error
            );
        }
    }
}

impl GenerationCatalog {
    pub(super) fn from_environment() -> Result<Self> {
        let directory_path = required_absolute_path("SEEDDESK_GENERATION_CATALOG")?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&directory_path)
            .with_context(|| {
                format!(
                    "open managed generation catalog {} without following links",
                    directory_path.display()
                )
            })?;
        Self::open(
            &directory_path,
            directory,
            required_absolute_path("SEEDDESK_CANONICAL_GENERATION")?,
            required_absolute_path("SEEDDESK_GENERATION_CONTROL")?,
            required_absolute_path("SEEDDESK_GENERATION_SNAPSHOTS")?,
        )
    }

    /// Catalog is opened without following symlinks; reload is refused unless candidates are copied
    /// into the protected resolved snapshot directory
    /// so source sandboxes cannot alter the account-owned installed tree.
    pub(super) fn open(
        directory_path: &Path,
        directory: File,
        canonical_ref: PathBuf,
        control_socket: PathBuf,
        snapshot_directory: PathBuf,
    ) -> Result<Self> {
        let catalog = Self {
            directory,
            canonical_ref,
            control_socket,
            snapshot_directory,
        };
        if catalog.canonical_ref.parent() != directory_path.parent() {
            bail!("managed canonical generation reference must be beside the catalog directory");
        }
        crate::runtime_trust::verify_desktop_entry(
            &catalog.snapshot_directory,
            crate::runtime_trust::RuntimeEntry::Directory,
        )
        .context("verify the managed generation snapshot directory")?;
        let _source_lease =
            seeddesk_core::generation_bundle::lifetime::CatalogLease::acquire(&catalog.directory)?;
        catalog.candidate_id(&GenerationTarget::Canonical)?;
        Ok(catalog)
    }

    /// Give the one snapshot worker its own reference to the already-opened
    /// catalog. Candidate paths remain descriptor-relative and no replacement
    /// of the user-owned catalog directory can redirect the worker elsewhere.
    pub(super) fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            directory: self
                .directory
                .try_clone()
                .context("clone managed generation catalog descriptor")?,
            canonical_ref: self.canonical_ref.clone(),
            control_socket: self.control_socket.clone(),
            snapshot_directory: self.snapshot_directory.clone(),
        })
    }

    pub(super) fn candidate_id(&self, target: &GenerationTarget) -> Result<String> {
        Ok(match target {
            GenerationTarget::Canonical => read_canonical_generation(&self.canonical_ref)?,
            GenerationTarget::Candidate(candidate_id) => {
                validate_candidate_id(candidate_id)?;
                candidate_id.clone()
            }
        })
    }

    #[cfg(test)]
    pub(super) fn snapshot(&self, target: &GenerationTarget) -> Result<CandidateSnapshot> {
        self.snapshot_with_deadline(target, None)
    }

    pub(super) fn snapshot_with_deadline(
        &self,
        target: &GenerationTarget,
        deadline: Option<&OperationDeadline>,
    ) -> Result<CandidateSnapshot> {
        if let Some(deadline) = deadline {
            deadline.check("begin candidate snapshot")?;
        }
        let _source_lease =
            seeddesk_core::generation_bundle::lifetime::CatalogLease::acquire(&self.directory)?;
        let candidate_id = self.candidate_id(target)?;
        let source = open_directory_at(&self.directory, &candidate_id)
            .with_context(|| format!("open generation candidate {candidate_id:?}"))?;
        let top_entries = directory_entry_names_bounded(&source, 3)?;
        let expected = BTreeSet::from([
            "applications".to_owned(),
            DESKTOP_BUNDLE_ENTRY.to_owned(),
            RENDERER_BUNDLE_ENTRY.to_owned(),
        ]);
        if top_entries != expected {
            bail!(
                "generation candidate {candidate_id:?} contains {top_entries:?}, expected exactly {expected:?}"
            );
        }
        let source_applications = open_directory_at(&source, "applications")
            .context("open candidate application directory")?;
        let application_names =
            directory_entry_names_bounded(&source_applications, MAX_APPLICATIONS)?;
        for artifact in &application_names {
            if !valid_application_artifact_name(artifact) {
                bail!("generation candidate artifact name {artifact:?} is unsafe");
            }
        }
        let mut declared_bytes = executable_size_at_nofollow(&source, DESKTOP_BUNDLE_ENTRY)?
            .checked_add(executable_size_at_nofollow(&source, RENDERER_BUNDLE_ENTRY)?)
            .context("generation bundle declared byte count overflow")?;
        if declared_bytes > MAX_GENERATION_BUNDLE_BYTES {
            bail!(
                "generation bundle exceeds the {} byte aggregate limit",
                MAX_GENERATION_BUNDLE_BYTES
            );
        }
        for artifact in &application_names {
            declared_bytes = declared_bytes
                .checked_add(executable_size_at_nofollow(&source_applications, artifact)?)
                .context("generation bundle declared byte count overflow")?;
            if declared_bytes > MAX_GENERATION_BUNDLE_BYTES {
                bail!(
                    "generation bundle exceeds the {} byte aggregate limit",
                    MAX_GENERATION_BUNDLE_BYTES
                );
            }
        }

        let snapshot_directory = self
            .snapshot_directory
            .join(format!("{candidate_id}-{}", Uuid::new_v4()));
        fs::create_dir(&snapshot_directory).context("create private generation snapshot")?;
        let applications = snapshot_directory.join("applications");
        let desktop = snapshot_directory.join(DESKTOP_BUNDLE_ENTRY);
        let renderer_executable = snapshot_directory.join(RENDERER_BUNDLE_ENTRY);
        let snapshot = CandidateSnapshot {
            candidate_id: candidate_id.clone(),
            directory: snapshot_directory,
            desktop,
            renderer_executable,
            applications,
            renderer_build_id: None,
            application_build_ids: BTreeMap::new(),
            active_comparison: None,
        };
        fs::set_permissions(&snapshot.directory, fs::Permissions::from_mode(0o700))?;
        fs::create_dir(&snapshot.applications)?;
        fs::set_permissions(&snapshot.applications, fs::Permissions::from_mode(0o700))?;

        let mut entries = BTreeMap::new();
        let mut budget = CandidateCopyBudget::default();
        entries.insert(
            DESKTOP_BUNDLE_ENTRY.to_owned(),
            copy_executable_at_nofollow(
                &source,
                DESKTOP_BUNDLE_ENTRY,
                &snapshot.desktop,
                0o555,
                &mut budget,
                deadline,
            )?,
        );
        entries.insert(
            RENDERER_BUNDLE_ENTRY.to_owned(),
            copy_executable_at_nofollow(
                &source,
                RENDERER_BUNDLE_ENTRY,
                &snapshot.renderer_executable,
                0o555,
                &mut budget,
                deadline,
            )?,
        );
        for artifact in &application_names {
            entries.insert(
                application_bundle_entry(artifact),
                copy_executable_at_nofollow(
                    &source_applications,
                    artifact,
                    &snapshot.applications.join(artifact),
                    0o500,
                    &mut budget,
                    deadline,
                )?,
            );
        }
        if directory_entry_names_bounded(&source, 3)? != expected
            || directory_entry_names_bounded(&source_applications, MAX_APPLICATIONS)?
                != application_names
        {
            bail!("generation candidate directory changed while it was being snapshotted");
        }
        let actual_id = generation_content_id(entries)?;
        if actual_id != candidate_id {
            bail!(
                "generation candidate {candidate_id} copied into a protected snapshot as content {actual_id}"
            );
        }
        if let Some(deadline) = deadline {
            deadline.check("finish candidate snapshot")?;
        }
        fs::set_permissions(&snapshot.applications, fs::Permissions::from_mode(0o500))?;
        fs::set_permissions(&snapshot.directory, fs::Permissions::from_mode(0o711))?;
        if let Some(deadline) = deadline {
            deadline.check("seal candidate snapshot")?;
        }
        Ok(snapshot)
    }
}

pub(super) fn read_canonical_generation(path: &Path) -> Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open canonical generation reference {}", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != 65 {
        bail!(
            "canonical generation reference {} is not a bounded regular file",
            path.display()
        );
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .with_context(|| format!("read canonical generation reference {}", path.display()))?;
    let candidate_id = contents
        .strip_suffix('\n')
        .context("canonical generation reference has no newline terminator")?;
    validate_candidate_id(candidate_id)?;
    Ok(candidate_id.to_owned())
}

pub(super) fn validate_candidate_id(candidate_id: &str) -> Result<()> {
    validate_opaque_request_id("candidate ID", candidate_id)
}

/// Every generation-control request carries one opaque caller-chosen identity
/// that the answer echoes back, so a caller can tell its own result from
/// another's. The broker reads no meaning out of it and only pins its shape.
pub(super) fn validate_opaque_request_id(description: &str, value: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        bail!("{description} is not a canonical lowercase SHA-256 digest");
    }
    Ok(())
}

pub(super) fn valid_application_artifact_name(artifact: &str) -> bool {
    !artifact.is_empty()
        && artifact.len() <= 64
        && artifact.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
}

fn open_directory_at(parent: &File, name: &str) -> Result<File> {
    open_file_at(parent, name, libc::O_RDONLY | libc::O_DIRECTORY)
}

fn open_file_at(parent: &File, name: &str, flags: libc::c_int) -> Result<File> {
    let name = CString::new(name).context("generation entry name contains a NUL byte")?;
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error()).context("open generation entry without links");
    }
    // SAFETY: openat returned a new owned descriptor on success.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

fn executable_size_at_nofollow(parent: &File, name: &str) -> Result<u64> {
    let source = open_file_at(parent, name, libc::O_RDONLY)?;
    let metadata = source.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        bail!("generation entry {name:?} is not an executable regular file");
    }
    if metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
        bail!(
            "generation entry {name:?} exceeds the {} byte artifact limit",
            MAX_GENERATION_ARTIFACT_BYTES
        );
    }
    Ok(metadata.len())
}

pub(super) fn directory_entry_names_bounded(
    directory: &File,
    max_entries: usize,
) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    // descriptor-path: in-process this process lists a directory it holds.
    for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
        .context("enumerate opened generation directory")?
    {
        let name = entry
            .context("read generation directory entry")?
            .file_name()
            .into_string()
            .map_err(|_| anyhow!("generation entry name is not UTF-8"))?;
        names.insert(name);
        if names.len() > max_entries {
            bail!("generation directory exceeds its {max_entries} entry limit");
        }
    }
    Ok(names)
}

fn copy_executable_at_nofollow(
    parent: &File,
    name: &str,
    target: &Path,
    mode: u32,
    budget: &mut CandidateCopyBudget,
    deadline: Option<&OperationDeadline>,
) -> Result<(u64, [u8; 32])> {
    let source = open_file_at(parent, name, libc::O_RDONLY)?;
    let metadata = source.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        bail!("generation entry {name:?} is not an executable regular file");
    }
    if metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
        bail!(
            "generation entry {name:?} exceeds the {} byte artifact limit",
            MAX_GENERATION_ARTIFACT_BYTES
        );
    }
    // Written by a child process so a concurrent broker fork while open for writing cannot cause
    // ETXTBSY when executing.
    copy_into_new_file_from_child(
        source,
        target,
        MAX_GENERATION_ARTIFACT_BYTES,
        deadline,
        &format!("copy generation entry {name:?}"),
    )?;
    let mut copy = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(target)
        .with_context(|| format!("open private generation file {}", target.display()))?;
    copy.set_permissions(fs::Permissions::from_mode(mode))
        .with_context(|| format!("seal private generation file {}", target.display()))?;
    let mut hash = Sha256::new();
    let mut length = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        if let Some(deadline) = deadline {
            deadline.check(&format!("digest generation entry {name:?}"))?;
        }
        let count = copy.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        length = length
            .checked_add(u64::try_from(count).expect("buffer count fits u64"))
            .context("generation entry length overflow")?;
        if length > MAX_GENERATION_ARTIFACT_BYTES {
            bail!(
                "generation entry {name:?} exceeds the {} byte artifact limit",
                MAX_GENERATION_ARTIFACT_BYTES
            );
        }
        budget.add(count)?;
    }
    // Ephemeral per-launch session state; skipping fsync avoids stalling activation behind
    // unrelated host disk writes.
    if let Some(deadline) = deadline {
        deadline.check(&format!("finish generation entry {name:?}"))?;
    }
    Ok((length, hash.finalize().into()))
}

/// Whether two artifacts hold the same bytes. `deadline` bounds the read the
/// way it bounds the candidate copy: running out is the failure of the
/// preparation this runs inside, never a guess about the answer.
pub(super) fn same_artifact_contents(
    left: &Path,
    right: &Path,
    deadline: Option<&OperationDeadline>,
) -> Result<bool> {
    let mut left = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(left)
        .context("open active generation artifact for comparison")?;
    let mut right = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(right)
        .context("open candidate generation artifact for comparison")?;
    let left_metadata = left.metadata()?;
    let right_metadata = right.metadata()?;
    if !left_metadata.is_file()
        || !right_metadata.is_file()
        || left_metadata.len() > MAX_GENERATION_ARTIFACT_BYTES
        || right_metadata.len() > MAX_GENERATION_ARTIFACT_BYTES
    {
        bail!("generation artifact comparison reached an invalid file");
    }
    if left_metadata.len() != right_metadata.len() {
        return Ok(false);
    }
    let mut left_buffer = [0_u8; 64 * 1024];
    let mut right_buffer = [0_u8; 64 * 1024];
    loop {
        if let Some(deadline) = deadline {
            deadline.check("compare generation artifacts")?;
        }
        let left_count = left.read(&mut left_buffer)?;
        let right_count = right.read(&mut right_buffer)?;
        if left_count != right_count || left_buffer[..left_count] != right_buffer[..right_count] {
            return Ok(false);
        }
        if left_count == 0 {
            return Ok(true);
        }
    }
}

/// Computes the bundle ID from copied entries via `crate::generation_bundle` (shared with publisher
/// and Mutator preview expectations);
/// must match the name the publisher gave the bundle.
pub(super) fn generation_content_id(entries: BTreeMap<String, (u64, [u8; 32])>) -> Result<String> {
    fold_generation_bundle(
        &entries
            .into_iter()
            .map(|(name, (bytes, sha256))| (name, GenerationArtifactDigest { bytes, sha256 }))
            .collect(),
    )
}

pub(super) fn required_absolute_path(variable: &str) -> Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var_os(variable).with_context(|| format!("{variable} is missing"))?,
    );
    if !path.is_absolute() {
        bail!("{variable} must be an absolute path");
    }
    Ok(path)
}

/// A complete answer to an export request. Refusal leaves the healthy worker
/// holding its state; a failed exchange is a separate `Result::Err`.
#[derive(Debug)]
pub(super) enum ExportState {
    Ready(serde_json::Value),
    Refused(String),
}

pub(super) struct DesktopWorker {
    child: Option<Child>,
    /// Retained after shutdown, so failure diagnostics and prepared replacements
    /// still identify the exact worker.
    process_id: Option<u32>,
    process_group: Option<u32>,
    input: Option<ChildStdin>,
    output: ChildStdout,
    /// False once a failed read or timed-out response desynchronizes the byte stream boundary;
    /// keep the worker for diagnostics and bounded shutdown, but never send another request (reload
    /// replaces it).
    exchange_usable: bool,
    /// Desktop state held by the generation, advanced only on a completed restore or exchange
    /// (never on send)
    /// so partial write failures do not desync broker state before worker retirement.
    held: Option<HeldDesktop>,
    pending: Option<PendingExchange>,
    /// An enclosing broker operation may shorten every worker exchange.
    pub(super) response_deadline: Option<Instant>,
    pub(super) protection_interrupted: bool,
    /// What the generation's own threads ring to be woken outside a request
    /// ([`seeddesk_core::desktop_protocol::DESKTOP_DOORBELL_FD_ENV`]).
    doorbell: Option<Arc<seeddesk_wait::Wake>>,
    #[cfg(test)]
    export_refusal: Option<(usize, String)>,
    pub(super) manifest: GenerationManifest,
    /// Validated declaration supplied by the last completed restore.
    restored_keyboard: Option<KeyboardPolicy>,
    clipboard_history: Option<crate::desktop_protocol::ClipboardHistoryPolicy>,
    restored_text_input: Option<crate::desktop_protocol::DesktopTextInput>,
    pub(super) path: PathBuf,
    runtime_exports: WorkerRuntimeExports,
}

#[derive(Default)]
struct WorkerRuntimeExports {
    owner: Option<seeddesk_core::activation_exports::AcceptanceOwner>,
    prepared: Option<seeddesk_core::activation_exports::PreparedExports>,
    active: Option<seeddesk_core::activation_exports::ActiveExports>,
    expected_epoch: u64,
    launcher: PathBuf,
    refreshing: bool,
    refresh_again: Option<RuntimeExportDeclaration>,
}

pub(super) type RuntimeExportDeclaration = (
    PathBuf,
    Vec<seeddesk_core::activation_exports::RuntimeExport>,
);
pub(super) type RuntimeExportPreparation =
    seeddesk_wait::Receiver<Result<seeddesk_core::activation_exports::PreparedExports>>;

/// What a generation holds after its last answer: that desktop as a request
/// shapes it, and what the answer composed. Both ends keep exactly this, so a
/// request names only what differs from it and an answer is rebuilt from it.
pub(super) struct HeldDesktop {
    discard: bool,
    /// What became of the generation's last answer, which the next request
    /// tells it.
    previous: crate::desktop_protocol::AdoptedAnswer,
    view: DesktopState,
    composed: ComposedOutputs,
}

impl HeldDesktop {
    fn of(answer: &DesktopState) -> Self {
        Self {
            discard: false,
            previous: crate::desktop_protocol::AdoptedAnswer::default(),
            view: answer.for_generation(),
            composed: ComposedOutputs::of(answer),
        }
    }
}

/// Bounds how long the generation has to raise its lock curtain (displays are already blanked and
/// input taken)
/// before being replaced by one started from the canonical desktop alone.
pub(super) const SESSION_PROTECTION_RESPONSE: Duration = Duration::from_secs(1);

/// Caps per-turn answer reads (e.g. multi-display image backgrounds) so the loop services other
/// waiting work between chunks
/// while the pipe remains readable.
const MAX_ANSWER_BYTES_PER_TURN: usize = 4 * 1024 * 1024;

/// In-flight generation request polled non-blockingly via `DesktopWorker::poll_answer` so the loop
/// keeps serving clients and protection;
/// retains `request` because the answer is only a delta against it.
pub(super) struct PendingExchange {
    deadline: ExchangeDeadline,
    response: authentication::PrivateBytes,
    /// Whether the session-protection bound holds this exchange.
    protection: bool,
    request: DesktopState,
    activity: DesktopActivity,
    kind: PendingKind,
    /// When the request was sent, on the measurement clock: the whole
    /// exchange is recorded once its answer is in, because no span on the
    /// loop covers a wait the loop no longer does.
    sent: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingKind {
    Key,
    Event,
    RuntimeExports,
}

impl PendingExchange {
    fn new(
        deadline: ExchangeDeadline,
        protection: bool,
        request: DesktopState,
        activity: DesktopActivity,
        kind: PendingKind,
    ) -> Self {
        Self {
            deadline,
            response: authentication::PrivateBytes(Vec::new()),
            protection,
            request,
            activity,
            kind,
            sent: crate::clock::measurement(),
        }
    }
}

pub(super) enum GenerationAnswer {
    RuntimeExports(Result<RuntimeExportDeclaration>),
    Key {
        state: DesktopState,
        action: DesktopAction,
        consumed: bool,
    },
    Event {
        state: DesktopState,
        action: DesktopAction,
    },
}

impl DesktopWorker {
    #[cfg(test)]
    pub(super) fn process_id(&self) -> Option<libc::pid_t> {
        self.child
            .as_ref()
            .and_then(|child| libc::pid_t::try_from(child.id()).ok())
    }

    /// An inert generation for in-process broker protocol tests. No child or
    /// exchange is started; tests exercise only broker-owned Wayland state.
    #[cfg(test)]
    pub(super) fn for_wayland_test() -> Self {
        Self {
            child: None,
            process_id: None,
            process_group: None,
            input: None,
            output: ChildStdout::from(OwnedFd::from(File::open("/dev/null").unwrap())),
            exchange_usable: false,
            held: None,
            pending: None,
            response_deadline: None,
            protection_interrupted: false,
            doorbell: None,
            export_refusal: None,
            restored_keyboard: None,
            clipboard_history: None,
            restored_text_input: None,
            runtime_exports: WorkerRuntimeExports::default(),
            manifest: GenerationManifest {
                contract_key: seeddesk_desktop_contract::current(),
                repository_application_launcher: None,
                service_relay_launcher_artifacts: Vec::new(),
                recovery_arguments: None,
                api_version: DESKTOP_API_VERSION,
                state_schema: DESKTOP_STATE_SCHEMA,
                build_id: "wayland-observation-test".to_owned(),
                policy: DesktopPolicy::default(),
                input_interest: InputInterest::default(),
                repository_application_environment: BTreeMap::new(),
                applications: Vec::new(),
            },
            path: PathBuf::new(),
        }
    }

    /// Computes the diff against held desktop state; both ends apply `pointer` and `input` via
    /// `write_event_facts` before diffing
    /// so event facts travel once in the event.
    fn changed_request(
        &mut self,
        state: &DesktopState,
        pointer: Option<crate::model::Point>,
        input: bool,
    ) -> Result<(DesktopState, DesktopChanges)> {
        let Some(held) = self.held.as_mut() else {
            bail!("the desktop generation holds no desktop yet, so there is nothing to change");
        };
        let mut request = state.for_generation();
        write_event_facts(&mut held.view, pointer, input);
        write_event_facts(&mut request, pointer, input);
        let changes = DesktopChanges::request(&held.view, &request);
        Ok((request, changes))
    }

    /// Rebuilds the answer state from the request and generation changes; `activity` remains the
    /// broker's own last-input record, which the generation cannot alter.
    fn adopt_answer(
        &mut self,
        mut request: DesktopState,
        changes: DesktopChanges,
        activity: DesktopActivity,
    ) -> Result<DesktopState> {
        let Some(held) = self.held.as_mut() else {
            return self.unexpected_response("desktop generation answered a desktop it never held");
        };
        if let Err(error) = changes.write_answer_into(&mut request, &held.composed) {
            self.exchange_usable = false;
            return Err(error.context("rebuild the desktop generation's answer"));
        }
        *held = HeldDesktop::of(&request);
        request.activity = activity;
        Ok(request)
    }

    pub(super) fn start(
        path: &Path,
        session: &ApplicationSession,
        namespace: RawFd,
        control_group: Option<&Path>,
    ) -> Result<Self> {
        Self::start_with_deadline(path, session, namespace, control_group, None)
    }

    /// `namespace` pins the broker's adopted session view. The fixed spawner
    /// starts the generation there, independently of each application's launch
    /// namespace, so replacing a generation cannot retain a launch's view.
    pub(super) fn start_with_deadline(
        path: &Path,
        session: &ApplicationSession,
        namespace: RawFd,
        control_group: Option<&Path>,
        deadline: Option<&OperationDeadline>,
    ) -> Result<Self> {
        Self::start_with_arguments(path, session, namespace, control_group, deadline, &[])
    }

    pub(super) fn start_with_arguments(
        path: &Path,
        session: &ApplicationSession,
        namespace: RawFd,
        control_group: Option<&Path>,
        deadline: Option<&OperationDeadline>,
        arguments: &[String],
    ) -> Result<Self> {
        // Headless tests pass the harness environment and clock to every generation because the
        // broker normally clears the environment, which would drop the test clock.
        #[cfg(test)]
        if let Some(harness) = session.harness.clone() {
            return Self::start_command(
                path,
                session,
                deadline,
                |path| session_command(path, session, Some(namespace), control_group),
                |command| {
                    command.args(arguments);
                    harness.prepare_generation(command);
                },
            );
        }
        Self::start_command(
            path,
            session,
            deadline,
            |path| session_command(path, session, Some(namespace), control_group),
            |command| {
                command.args(arguments);
            },
        )
    }

    /// Starts the headless harness's first generation as the test user with the harness
    /// environment, using the same handshake and exchange as
    /// [`DesktopWorker::start_with_deadline`]; see `compositor/headless/generations.rs`.
    #[cfg(test)]
    pub(super) fn start_headless(path: &Path, session: &ApplicationSession) -> Result<Self> {
        assert!(
            session.harness.is_some(),
            "only a headless session's broker starts a generation this way"
        );
        Self::start_with_deadline(path, session, -1, None, None)
    }

    fn start_command(
        path: &Path,
        session: &ApplicationSession,
        deadline: Option<&OperationDeadline>,
        command: impl Fn(&Path) -> Command,
        prepare: impl FnOnce(&mut Command),
    ) -> Result<Self> {
        if let Some(deadline) = deadline {
            deadline.check("start candidate desktop generation")?;
        }
        let metadata = fs::symlink_metadata(path)
            .with_context(|| format!("desktop generation {} is missing", path.display()))?;
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.permissions().mode() & 0o111 == 0
        {
            bail!(
                "desktop generation {} must be a real executable file",
                path.display()
            );
        }
        // Probe metadata CLI first to reject old branches that reuse the numeric epoch but do live
        // work in Hello.
        let query_deadline =
            OperationDeadline::after(GENERATION_PROTOCOL_TIMEOUT, "desktop contract query");
        let output = bounded_application_probe_output(
            command(path)
                .env_clear()
                .arg("--seeddesk-desktop-contract-key"),
            Some(deadline.unwrap_or(&query_deadline)),
            MAX_BUILD_ID_OUTPUT_BYTES,
            "desktop contract identity query",
        )?;
        ensure!(
            output.status.success(),
            "desktop contract identity query was refused. {}",
            crate::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED
        );
        let key = seeddesk_core::desktop_contract::ContractKey::parse(
            std::str::from_utf8(&output.stdout)
                .context("desktop contract identity is not UTF-8")?
                .trim(),
        )
        .map_err(anyhow::Error::msg)?;
        ensure!(
            key == seeddesk_desktop_contract::current(),
            "desktop contract identity does not match the broker. {}",
            crate::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED
        );
        let mut command = command(path);
        command
            .env_clear()
            .env(
                seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV,
                session
                    .layout
                    .resolve(crate::locations::ARTIFACT_DIRECTORY)
                    .join(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY),
            )
            .env("SEEDDESK_RUNTIME_LAYOUT", "account-v1")
            .env("RUST_BACKTRACE", "full")
            .env(
                "SEEDDESK_GENERATION_CONTROL",
                std::env::var_os("SEEDDESK_GENERATION_CONTROL").unwrap_or_default(),
            )
            .envs(
                [
                    "XDG_CONFIG_HOME",
                    "XDG_CONFIG_DIRS",
                    "XKB_DEFAULT_RULES",
                    "XKB_DEFAULT_MODEL",
                    "XKB_DEFAULT_LAYOUT",
                    "XKB_DEFAULT_VARIANT",
                    "XKB_DEFAULT_OPTIONS",
                ]
                .into_iter()
                .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
            )
            // The generation hosts portal, media, notification, and tray helpers; give this clean
            // process the canonical desktop identity so its descendants select SeedDesk session
            // behavior.
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", SEEDDESK_DESKTOP_IDENTITY)
            .env("XDG_SESSION_DESKTOP", SEEDDESK_DESKTOP_IDENTITY)
            .env("DESKTOP_SESSION", SEEDDESK_DESKTOP_IDENTITY)
            .env("GNOME_DESKTOP_SESSION_ID", SEEDDESK_DESKTOP_IDENTITY);
        let (owner, observer) = seeddesk_core::activation_exports::acceptance_pair()?;
        let observer = observer.into_descriptor();
        // The session command's refusal of a root or mismatched account,
        // which the spawner's launch does not carry over.
        session
            .broker_credentials()
            .validate_session(session.uid)
            .with_context(|| format!("start desktop generation {}", path.display()))?;
        // Its threads ring this when something they finished needs taking
        // in, so the generation asks for no wake-ups on a timer to look.
        let doorbell = Arc::new(seeddesk_wait::Wake::new()?);
        let mut launch = crate::spawner::ChildCommand::from_command(&command);
        launch
            .current_dir(".")
            .inherit(observer.as_fd(), crate::spawner::Slot::RUNTIME_ACCEPTANCE)
            .env(
                seeddesk_core::activation_exports::ACCEPTANCE_FD_ENV,
                crate::spawner::ChildValue::number(crate::spawner::Slot::RUNTIME_ACCEPTANCE),
            )
            .inherit(doorbell.as_fd(), crate::spawner::Slot::DESKTOP_DOORBELL)
            .env(
                seeddesk_core::desktop_protocol::DESKTOP_DOORBELL_FD_ENV,
                crate::spawner::ChildValue::number(crate::spawner::Slot::DESKTOP_DOORBELL),
            );
        let start = || -> io::Result<std::process::Child> {
            let mut prepared = launch.prepare()?;
            prepared
                .command()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .process_group(0);
            prepare(prepared.command());
            prepared.spawn()
        };
        let mut child =
            start().with_context(|| format!("start desktop generation {}", path.display()))?;
        let setup = (|| -> Result<_> {
            if let Some(deadline) = deadline {
                deadline.check("spawn candidate desktop generation")?;
            }
            let input = child
                .stdin
                .take()
                .context("desktop generation has no stdin")?;
            let output = child
                .stdout
                .take()
                .context("desktop generation has no stdout")?;
            // Both directions, because the request is as large as a small
            // response and travels just as often.
            let request_capacity = widen_protocol_pipe(input.as_raw_fd());
            let response_capacity = widen_protocol_pipe(output.as_raw_fd());
            set_nonblocking(output.as_raw_fd())
                .context("make desktop generation response pipe nonblocking")?;
            info!(
                event = "desktop_generation_pipes",
                request_capacity, response_capacity
            );
            Ok((input, output))
        })();
        let (input, output) = match setup {
            Ok(pipes) => pipes,
            Err(error) => {
                terminate_child_process_group(child, "desktop generation during startup");
                return Err(error);
            }
        };
        let process_group = child.id();
        let mut worker = Self {
            child: Some(child),
            process_id: Some(process_group),
            process_group: Some(process_group),
            input: Some(input),
            output,
            exchange_usable: true,
            held: None,
            pending: None,
            response_deadline: None,
            protection_interrupted: false,
            doorbell: Some(doorbell),
            #[cfg(test)]
            export_refusal: None,
            restored_keyboard: None,
            clipboard_history: None,
            restored_text_input: None,
            runtime_exports: WorkerRuntimeExports::default(),
            manifest: GenerationManifest {
                contract_key: seeddesk_desktop_contract::current(),
                repository_application_launcher: None,
                service_relay_launcher_artifacts: Vec::new(),
                recovery_arguments: None,
                api_version: 0,
                state_schema: 0,
                build_id: String::new(),
                policy: DesktopPolicy::default(),
                input_interest: InputInterest::default(),
                repository_application_environment: BTreeMap::new(),
                applications: Vec::new(),
            },
            path: path.to_path_buf(),
        };
        let response = {
            let _span = performance::span(Phase::GenerationHello);
            worker.request_with_deadline(
                &WireRequest::Hello {
                    api_version: DESKTOP_API_VERSION,
                    // The managed service states the home in an environment
                    // variable, which the session refuses to read as anything
                    // but UTF-8, so this conversion never replaces a byte.
                    session_home: session.home.to_string_lossy().into_owned(),
                    session_user: session.user.clone(),
                    seeddesk_checkout: std::env::var_os("SEEDDESK_PROJECT_ROOT")
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                        .map(|path| {
                            std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec()
                        }),
                },
                deadline,
            )?
        };
        let manifest = accepted_generation_manifest(response)?;
        validate_policy(&manifest.policy).context("validate desktop generation policy")?;
        validate_xkb_policy(&manifest.policy).context("compile desktop generation keymap")?;
        validate_application_environment(&manifest.repository_application_environment)
            .context("validate desktop generation repository application environment")?;
        validate_application_registry(&manifest.applications)
            .context("validate desktop generation application registry")?;
        let bound = worker.request_with_deadline(
            &WireRequest::BindContract {
                key: seeddesk_desktop_contract::current(),
            },
            deadline,
        )?;
        match bound {
            WireResponse::ContractBound => {}
            WireResponse::Rejected { reason } => {
                bail!("desktop contract binding refused: {reason}")
            }
            _ => bail!("desktop generation did not acknowledge contract binding"),
        }
        worker.runtime_exports.owner = Some(owner);
        let launcher_source = PathBuf::from("/proc/self/exe");
        let launcher_storage = session
            .layout
            .resolve(crate::locations::ARTIFACT_DIRECTORY)
            .parent()
            .context("locate the launcher lease store")?
            .to_path_buf();
        #[cfg(test)]
        let launcher_source = if session.harness.is_some() {
            crate::compositor::headless::generation_executable()?
                .with_file_name("seeddesk-session-bus-holder")
        } else {
            launcher_source
        };
        let mut launcher = session
            .runtime_export_launcher
            .lock()
            .map_err(|_| anyhow!("runtime launcher lease was poisoned"))?;
        if launcher.is_none() {
            *launcher = Some(seeddesk_core::activation_exports::ExportLauncher::prepare(
                File::open(&launcher_source).context("open the descriptor launcher")?,
                &launcher_storage,
            )?);
        }
        worker.runtime_exports.launcher =
            launcher.as_ref().expect("prepared launcher").executable();
        worker.manifest = manifest;
        Ok(worker)
    }

    pub(super) fn keyboard_after_restore(&self) -> &KeyboardPolicy {
        self.restored_keyboard
            .as_ref()
            .unwrap_or(&self.manifest.policy.keyboard)
    }

    /// The clipboard history policy in force: the last one configured or
    /// restored, and otherwise the one the manifest starts from.
    pub(super) fn clipboard_history_policy(
        &self,
    ) -> &crate::desktop_protocol::ClipboardHistoryPolicy {
        self.clipboard_history
            .as_ref()
            .unwrap_or(&self.manifest.policy.clipboard_history)
    }

    pub(super) fn configure_clipboard_history(
        &mut self,
        policy: crate::desktop_protocol::ClipboardHistoryPolicy,
    ) {
        self.clipboard_history = Some(policy);
    }

    pub(super) fn text_input_after_restore(
        &self,
    ) -> Option<crate::desktop_protocol::DesktopTextInput> {
        self.restored_text_input.clone()
    }

    pub(super) fn restore(
        &mut self,
        state: &DesktopState,
        repository_catalog: &RepositoryCatalog,
    ) -> Result<DesktopState> {
        self.restore_with_deadline(state, repository_catalog, None)
    }

    pub(super) fn restore_with_deadline(
        &mut self,
        state: &DesktopState,
        repository_catalog: &RepositoryCatalog,
        deadline: Option<&OperationDeadline>,
    ) -> Result<DesktopState> {
        let _span = performance::span(Phase::GenerationRestore);
        let catalog_id = repository_catalog_identity(repository_catalog);
        if state.repository_catalog_id != catalog_id {
            bail!("desktop state and repository app catalog identities differ");
        }
        let response = self.request_with_deadline(
            &WireRequest::Restore {
                state: state.for_generation(),
                // Supplies the bounded repository catalog on every Restore (activation boundary) so
                // old bundles stay reloadable without protocol-level cache-eviction policy.
                repository_catalog: Some(repository_catalog.clone()),
            },
            deadline,
        )?;
        match response {
            WireResponse::Restored {
                state: migrated,
                keyboard,
                clipboard_history,
                text_input,
                theme,
            } => {
                crate::desktop_protocol::validate_clipboard_history_policy(&clipboard_history)
                    .context("validate the restored clipboard history policy")?;
                if let Some(context) = &text_input {
                    crate::desktop_protocol::validate_desktop_text_input(
                        context,
                        &migrated.outputs,
                    )?;
                    if migrated.appearance.lock_screen {
                        bail!("locked restore exposes a text context");
                    }
                }
                self.restored_text_input = text_input;
                validate_xkb_keyboard(&keyboard).context("validate restored keyboard")?;
                self.restored_keyboard = Some(keyboard);
                self.clipboard_history = Some(clipboard_history);
                self.held = Some(HeldDesktop::of(&migrated));
                self.prepare_runtime_exports(deadline)?;
                // A candidate that is then refused stops answering, and the
                // generation that stays says its own theme with its next
                // samples.
                record_theme(theme);
                Ok(migrated)
            }
            WireResponse::Rejected { reason } => {
                self.held = None;
                bail!("desktop generation rejected state migration: {reason}")
            }
            _ => self.unexpected_response(
                "desktop generation returned the wrong state-migration response",
            ),
        }
    }

    pub(super) fn runtime_export_epoch(&self) -> u64 {
        self.runtime_exports
            .active
            .as_ref()
            .map_or(0, |active| active.epoch())
    }

    pub(super) fn expect_runtime_export_epoch(&mut self, epoch: u64) {
        self.runtime_exports.expected_epoch = epoch;
    }

    fn prepare_runtime_exports(&mut self, deadline: Option<&OperationDeadline>) -> Result<()> {
        if self.runtime_exports.owner.is_none()
            || self.runtime_exports.prepared.is_some()
            || self.runtime_exports.active.is_some()
        {
            return Ok(());
        }
        let response = self.request_with_deadline(
            &WireRequest::RuntimeExports {
                launcher: self.runtime_exports.launcher.clone(),
            },
            deadline,
        )?;
        let WireResponse::RuntimeExports {
            publication,
            exports,
        } = response
        else {
            bail!("desktop worker did not declare its runtime exports");
        };
        ensure!(
            publication.is_absolute(),
            "runtime publication is not absolute"
        );
        let receiver = self.stage_runtime_exports(publication, exports)?;
        let wait =
            OperationDeadline::after(GENERATION_PROTOCOL_TIMEOUT, "runtime export preparation");
        let delivered = receiver
            .recv_within(&deadline.unwrap_or(&wait).bound())?
            .context("runtime export preparation stopped")?;
        let prepared = delivered.context("runtime export preparation exceeded its deadline")??;
        if let Some(deadline) = deadline {
            deadline.check("prepare runtime exports")?;
        }
        self.runtime_exports.prepared = Some(prepared);
        Ok(())
    }

    fn stage_runtime_exports(
        &self,
        publication: PathBuf,
        exports: Vec<seeddesk_core::activation_exports::RuntimeExport>,
    ) -> Result<RuntimeExportPreparation> {
        // Capture while the worker still owns its unreaped child identity to prevent PID reuse
        // races in the background.
        let executable =
            seeddesk_core::activation_exports::ExportExecutable::for_process(self.pid())?;
        // Runtime catalogs need neither writes beside the installed image
        // nor executable copies. The owned generation's process entry stays
        // readable while the broker protects its own credentials.
        let storage = publication
            .parent()
            .context("runtime catalog store")?
            .to_path_buf();
        let expected = if self.runtime_exports.active.is_some() {
            self.runtime_export_epoch()
        } else {
            self.runtime_exports.expected_epoch
        };
        static EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let epoch = EPOCH.fetch_add(1, Ordering::Relaxed);
        // Materialization and cleanup preparation run on a resource worker,
        // never as file writes on the compositor thread.
        let (sender, receiver) = seeddesk_wait::sync_channel(1)?;
        thread::Builder::new()
            .name("runtime-export-preparation".into())
            .spawn(move || {
                let prepared = seeddesk_core::activation_exports::PreparedExports::prepare(
                    executable,
                    &storage,
                    &publication,
                    expected,
                    epoch,
                    &exports,
                );
                // If the transaction expired, the worker drops only its private
                // preparation. A late result can never publish anything.
                let _ = sender.send(prepared);
            })?;
        Ok(receiver)
    }

    pub(super) fn begin_runtime_export_refresh(
        &mut self,
        publication: PathBuf,
        exports: Vec<seeddesk_core::activation_exports::RuntimeExport>,
    ) -> Result<Option<RuntimeExportPreparation>> {
        seeddesk_core::activation_exports::validate_exports(&exports)?;
        ensure!(
            publication.is_absolute(),
            "runtime publication is not absolute"
        );
        if self.runtime_export_epoch() == 0 {
            return Ok(None);
        }
        if self.runtime_exports.refreshing {
            // A declaration request consumes the generation's observation.
            // Retain the latest one while a previous preparation finishes;
            // dropping it here could leave bridges stale until another change.
            self.runtime_exports.refresh_again = Some((publication, exports));
            return Ok(None);
        }
        let receiver = self.stage_runtime_exports(publication, exports)?;
        self.runtime_exports.refreshing = true;
        Ok(Some(receiver))
    }

    pub(super) fn finish_runtime_export_refresh(
        &mut self,
        prepared: Result<seeddesk_core::activation_exports::PreparedExports>,
    ) -> Result<()> {
        self.runtime_exports.refreshing = false;
        self.runtime_exports.prepared = Some(prepared?);
        self.commit_runtime_exports(self.runtime_export_epoch())
    }

    pub(super) fn take_queued_runtime_export_refresh(
        &mut self,
    ) -> Option<RuntimeExportDeclaration> {
        self.runtime_exports.refresh_again.take()
    }

    pub(super) fn commit_runtime_exports(&mut self, previous_epoch: u64) -> Result<()> {
        if self.runtime_exports.owner.is_none()
            || (self.runtime_exports.active.is_some() && self.runtime_exports.prepared.is_none())
        {
            return Ok(());
        }
        let prepared = self
            .runtime_exports
            .prepared
            .take()
            .context("runtime exports were not prepared")?;
        // The notification host remains gated until acceptance. Sending this
        // one-byte signal before rename is safe: no candidate discovery path
        // is published, and a failed rename drops the candidate and its owner.
        self.runtime_exports
            .owner
            .as_mut()
            .expect("checked owner")
            .accept()?;
        let active = prepared.commit(previous_epoch)?;
        self.runtime_exports.active = Some(active);
        Ok(())
    }

    /// Asks this generation for its private state, which only it holds, so
    /// that a successor restored with it carries on where it stands.
    pub(super) fn export(&mut self) -> Result<ExportState> {
        let response = self.request(&WireRequest::Export)?;
        // Exercise a healthy refusal at the broker boundary while the real
        // generation remains live. Request, transfer and decode still run;
        // real transport failures and actual refusals are never replaced.
        #[cfg(test)]
        let response = match response {
            WireResponse::Exported { .. } if self.export_refusal.is_some() => {
                let (remaining, reason) = self.export_refusal.take().unwrap();
                if remaining == 0 {
                    WireResponse::Rejected { reason }
                } else {
                    self.export_refusal = Some((remaining - 1, reason));
                    response
                }
            }
            response => response,
        };
        match response {
            WireResponse::Exported { generation_state } => Ok(ExportState::Ready(generation_state)),
            WireResponse::Rejected { reason } => Ok(ExportState::Refused(reason)),
            _ => self.unexpected_response("desktop generation returned the wrong export response"),
        }
    }

    /// Refuse one successfully decoded export after `preceding` exports.
    /// Headless tests keep the real process, private state and protocol path.
    #[cfg(test)]
    pub(super) fn refuse_export_for_test(&mut self, preceding: usize, reason: &str) {
        assert!(self.export_refusal.is_none());
        self.export_refusal = Some((preceding, reason.to_owned()));
    }

    /// Sends one key asynchronously against the desktop state; the answer (state, action, whether
    /// the focused client kept it) arrives via [`DesktopWorker::poll_answer`] without blocking the
    /// broker loop.
    pub(super) fn send_key(
        &mut self,
        state: &DesktopState,
        key: KeyPress,
        source: crate::desktop_protocol::KeyInputSource,
        press_sequence: Option<u64>,
    ) -> Result<()> {
        source.validate()?;
        let (request, changes) = self.changed_request(state, None, true)?;
        let protection = state.power.lock_required;
        let previous = self.previous_answer();
        let deadline = self.write_request(
            &WireRequest::Key {
                key,
                source,
                press_sequence,
                previous,
                changes,
            },
            protection.then(|| GENERATION_RESPONSE.deadline(SESSION_PROTECTION_RESPONSE)),
        )?;
        self.pending = Some(PendingExchange::new(
            deadline,
            protection,
            request,
            state.activity,
            PendingKind::Key,
        ));
        Ok(())
    }

    /// Sends an event asynchronously like [`DesktopWorker::send_key`]. When `lock_required`, the
    /// generation must answer within [`SESSION_PROTECTION_RESPONSE`] or be replaced to raise the
    /// lock curtain from the canonical desktop alone.
    pub(super) fn send_event(&mut self, state: &DesktopState, event: DesktopEvent) -> Result<()> {
        let protection = state.power.lock_required;
        let (request, changes) =
            self.changed_request(state, event_pointer(&event), is_input_event(&event))?;
        let previous = self.previous_answer();
        let deadline = self.write_request(
            &WireRequest::event(event, previous, changes),
            protection.then(|| GENERATION_RESPONSE.deadline(SESSION_PROTECTION_RESPONSE)),
        );
        let deadline = match deadline {
            Ok(deadline) => deadline,
            Err(error) => {
                if protection && !self.exchange_usable {
                    self.protection_interrupted = true;
                }
                return Err(error);
            }
        };
        self.pending = Some(PendingExchange::new(
            deadline,
            protection,
            request,
            state.activity,
            PendingKind::Event,
        ));
        Ok(())
    }

    pub(super) fn send_runtime_exports(&mut self, state: &DesktopState) -> Result<()> {
        let deadline = self.write_request(
            &WireRequest::RuntimeExports {
                launcher: self.runtime_exports.launcher.clone(),
            },
            None,
        )?;
        self.pending = Some(PendingExchange::new(
            deadline,
            false,
            state.clone(),
            state.activity,
            PendingKind::RuntimeExports,
        ));
        Ok(())
    }

    /// Abandons any pending request for immediate session protection; displays are already blanked
    /// and input taken, so a busy generation is replaced rather than trusted to raise the lock
    /// curtain in time.
    pub(super) fn interrupt_for_protection(&mut self) -> bool {
        if self.pending.take().is_none() {
            return false;
        }
        self.exchange_usable = false;
        self.protection_interrupted = true;
        true
    }

    /// Holds the unanswered request to `limit` as well, on the response
    /// watchdog's clock.
    pub(super) fn bound_pending(&mut self, limit: Instant) {
        if let Some(pending) = self.pending.as_mut() {
            pending.deadline.shorten(limit);
        }
    }

    /// When the unanswered request is given up on, on the response
    /// watchdog's clock.
    pub(super) fn pending_answer_deadline(&self) -> Option<Instant> {
        self.pending
            .as_ref()
            .map(|pending| pending.deadline.expires_at())
    }

    /// The response pipe, for the loop to be woken by: a copy of the
    /// descriptor, because the worker keeps reading through its own.
    pub(super) fn response_descriptor(&self) -> io::Result<OwnedFd> {
        self.output.as_fd().try_clone_to_owned()
    }

    /// The doorbell the generation rings, for the loop to be woken by and to
    /// clear; nothing for a worker that was started without one.
    pub(super) fn doorbell(&self) -> Option<Arc<seeddesk_wait::Wake>> {
        self.doorbell.clone()
    }

    /// Non-blocking read of a complete pending answer. When idle, any pipe bytes or EOF are
    /// reported as broken immediately because future responses can no longer be paired with
    /// requests.
    pub(super) fn poll_answer(&mut self) -> Result<Option<GenerationAnswer>> {
        if self.pending.is_none() {
            return self.poll_idle().map(|()| None);
        }
        let line = match self.read_available() {
            Ok(Some(line)) => line,
            Ok(None) => {
                self.check_answer_deadline()?;
                return Ok(None);
            }
            Err(error) => {
                let protection = self
                    .pending
                    .take()
                    .is_some_and(|pending| pending.protection);
                self.exchange_usable = false;
                self.protection_interrupted |= protection;
                return Err(error.context("read desktop generation response"));
            }
        };
        let pending = self
            .pending
            .take()
            .expect("a whole answer belongs to the pending request");
        self.finish_answer(pending, line).map(Some)
    }

    /// Blocks until the pending answer arrives or `min(bound, exchange deadline)` expires; used
    /// only when operations cannot overlap (handoff, export), and breaching `bound` abandons the
    /// generation like an exchange timeout.
    pub(super) fn wait_answer(&mut self, bound: Instant) -> Result<GenerationAnswer> {
        if let Some(pending) = self.pending.as_mut() {
            pending.deadline.shorten(bound);
        }
        loop {
            let Some(deadline) = self.pending_answer_deadline() else {
                bail!("no desktop generation request is waiting for an answer");
            };
            if let Some(answer) = self.poll_answer()? {
                return Ok(answer);
            }
            if let Err(error) = seeddesk_wait::ready(
                &self.output,
                seeddesk_wait::Interest::Readable,
                &GENERATION_RESPONSE.until(deadline),
            ) {
                self.pending = None;
                self.exchange_usable = false;
                return Err(error).context("poll desktop generation response");
            }
        }
    }

    fn check_answer_deadline(&mut self) -> Result<()> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(());
        };
        if !GENERATION_RESPONSE.expired(pending.deadline.expires_at()) {
            return Ok(());
        }
        let pending = self.pending.take().expect("checked above");
        self.exchange_usable = false;
        self.protection_interrupted |= pending.protection;
        bail!(
            "desktop generation response read timed out{}; the pipe holds {}",
            if pending.protection {
                " while the session had to be protected"
            } else {
                ""
            },
            describe_pipe_fill(self.output.as_raw_fd())
        )
    }

    fn poll_idle(&mut self) -> Result<()> {
        if !self.exchange_usable {
            return Ok(());
        }
        let mut probe = [0_u8; 1];
        match self.output.read(&mut probe) {
            Ok(0) => {
                self.exchange_usable = false;
                bail!("desktop generation exited while it had nothing to answer")
            }
            Ok(_) => {
                self.exchange_usable = false;
                bail!("desktop generation wrote a response to no request")
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(())
            }
            Err(error) => {
                self.exchange_usable = false;
                Err(error).context("read idle desktop generation response pipe")
            }
        }
    }

    /// Appends whatever the pipe holds to the pending answer, a bounded amount
    /// per call so that one large answer arriving cannot hold the loop, and
    /// returns the answer once its terminating newline has arrived.
    fn read_available(&mut self) -> Result<Option<Vec<u8>>> {
        let pending = self
            .pending
            .as_mut()
            .expect("only a pending request has an answer to read");
        let message = &mut pending.response;
        let mut taken = 0;
        while taken < MAX_ANSWER_BYTES_PER_TURN {
            let accumulated = message.len();
            message
                .write_all(&[0; PROTOCOL_READ_CHUNK])
                .context("grow private desktop response buffer")?;
            let count = match self.output.read(&mut message.0[accumulated..]) {
                Ok(count) => count,
                Err(error) => {
                    authentication::zero_bytes(&mut message.0[accumulated..]);
                    message.0.truncate(accumulated);
                    match error.kind() {
                        io::ErrorKind::WouldBlock => return Ok(None),
                        io::ErrorKind::Interrupted => continue,
                        _ => return Err(error.into()),
                    }
                }
            };
            message.0.truncate(accumulated + count);
            if count == 0 {
                bail!("desktop generation exited before responding");
            }
            taken += count;
            pending.deadline.progressed();
            // As in [`read_protocol_line`]: only the bytes this read added can
            // hold the terminator.
            if message.len() > MAX_PROTOCOL_MESSAGE_BYTES {
                bail!("desktop generation response exceeded the exact protocol message limit");
            }
            if message.last() == Some(&b'\n') {
                message.pop();
                return Ok(Some(std::mem::take(&mut message.0)));
            }
            if message[accumulated..].contains(&b'\n') {
                bail!("desktop generation emitted multiple protocol responses at once");
            }
        }
        Ok(None)
    }

    fn finish_answer(
        &mut self,
        pending: PendingExchange,
        line: Vec<u8>,
    ) -> Result<GenerationAnswer> {
        let line = authentication::PrivateBytes(line);
        let recorder = performance::recorder();
        let exchange = crate::clock::measured_since(pending.sent);
        // `generation_transfer` keeps its meaning — the request written and
        // its answer read, the pipe, the scheduler, and the generation's own
        // work — and the request class covers the same whole exchange.
        recorder.record(Phase::GenerationTransfer, exchange, None);
        recorder.record(
            match pending.kind {
                PendingKind::Key => Phase::GenerationKey,
                PendingKind::Event | PendingKind::RuntimeExports => Phase::GenerationEvent,
            },
            exchange,
            None,
        );
        recorder.count(Counter::GenerationResponseBytes, line.len() as u64);
        let response = {
            let _span = performance::span(Phase::GenerationDecode);
            match serde_json::from_slice(&line).context("decode desktop generation response") {
                Ok(response) => response,
                Err(error) => {
                    self.exchange_usable = false;
                    return Err(error);
                }
            }
        };
        match (pending.kind, response) {
            (
                PendingKind::RuntimeExports,
                WireResponse::RuntimeExports {
                    publication,
                    exports,
                },
            ) => Ok(GenerationAnswer::RuntimeExports(Ok((publication, exports)))),
            (PendingKind::RuntimeExports, WireResponse::Rejected { reason }) => {
                Ok(GenerationAnswer::RuntimeExports(Err(anyhow!(reason))))
            }
            (PendingKind::RuntimeExports, _) => self.unexpected_response(
                "desktop generation returned the wrong runtime export response",
            ),
            (
                PendingKind::Key,
                WireResponse::Key {
                    changes,
                    action,
                    consumed,
                    samples,
                    theme,
                },
            ) => {
                if let Err(error) = record_generation_samples(&samples) {
                    self.exchange_usable = false;
                    return Err(error);
                }
                record_theme(theme);
                let state = self.adopt_answer(pending.request, changes, pending.activity)?;
                Ok(GenerationAnswer::Key {
                    state,
                    action,
                    consumed,
                })
            }
            (
                PendingKind::Event,
                WireResponse::Updated {
                    changes,
                    action,
                    samples,
                    theme,
                },
            ) => {
                if let Err(error) = record_generation_samples(&samples) {
                    self.exchange_usable = false;
                    return Err(error);
                }
                record_theme(theme);
                let state = self.adopt_answer(pending.request, changes, pending.activity)?;
                Ok(GenerationAnswer::Event { state, action })
            }
            (PendingKind::Key, WireResponse::Rejected { reason }) => {
                self.held = None;
                bail!("desktop generation rejected key event: {reason}")
            }
            (PendingKind::Event, WireResponse::Rejected { reason }) => {
                self.held = None;
                bail!("desktop generation rejected input event: {reason}")
            }
            (PendingKind::Key, _) => {
                self.unexpected_response("desktop generation returned the wrong key response")
            }
            (PendingKind::Event, _) => self
                .unexpected_response("desktop generation returned the wrong input-event response"),
        }
    }

    /// Settles the last proposal before the next request or export, keeping the proposed public
    /// baseline (corrected by the next delta) while the generation holds the opaque checkpoint;
    /// `adopted_at` is the physical press count when settled.
    pub(super) fn settle_answer(&mut self, adopted: bool, adopted_at: u64) {
        if let Some(held) = &mut self.held {
            held.discard = !adopted;
            held.previous = crate::desktop_protocol::AdoptedAnswer {
                at_press: adopted.then_some(adopted_at),
            };
        }
    }

    /// What became of the last answer, told once to the next request.
    fn previous_answer(&mut self) -> crate::desktop_protocol::AdoptedAnswer {
        self.held
            .as_mut()
            .map(|held| std::mem::take(&mut held.previous))
            .unwrap_or_default()
    }

    /// Whether a restore has handed this generation a desktop, which every
    /// later exchange changes rather than restates.
    pub(super) fn holds_desktop(&self) -> bool {
        self.held.is_some()
    }

    /// Whether another request can be assigned its response unambiguously.
    pub(super) fn exchange_usable(&self) -> bool {
        self.exchange_usable
    }

    fn unexpected_response<T>(&mut self, message: &'static str) -> Result<T> {
        self.exchange_usable = false;
        bail!("{message}")
    }

    fn request(&mut self, request: &WireRequest) -> Result<WireResponse> {
        self.request_with_deadline(request, None)
    }

    fn request_with_deadline(
        &mut self,
        request: &WireRequest,
        outer_deadline: Option<&OperationDeadline>,
    ) -> Result<WireResponse> {
        // An operation's deadline is a promise about that operation, carried
        // over onto this exchange's own watchdog by what remains of it.
        let outer = outer_deadline.map(|outer| GENERATION_RESPONSE.now() + outer.remaining());
        // The wait covers the pipe, the scheduler, and the generation's own
        // work. Subtracting what the generation reports it spent is what
        // separates a slow desktop policy from a slow exchange.
        let transfer = performance::span(Phase::GenerationTransfer);
        let mut deadline = self.write_request(request, outer)?;
        let exchange = read_protocol_line(&mut self.output, &mut deadline);
        drop(transfer);
        let line = match exchange {
            Ok(line) => authentication::PrivateBytes(line),
            Err(error) => {
                self.exchange_usable = false;
                self.protection_interrupted = yielded_to_session_protection(&error);
                return Err(error);
            }
        };
        performance::recorder().count(Counter::GenerationResponseBytes, line.len() as u64);
        let _span = performance::span(Phase::GenerationDecode);
        match serde_json::from_slice(&line).context("decode desktop generation response") {
            Ok(response) => Ok(response),
            Err(error) => {
                self.exchange_usable = false;
                Err(error)
            }
        }
    }

    /// Encodes and writes one request, returning its answer deadline. Only one request may be in
    /// flight at a time because responses are matched strictly in FIFO arrival order.
    fn write_request(
        &mut self,
        request: &WireRequest,
        outer: Option<Instant>,
    ) -> Result<ExchangeDeadline> {
        if !self.exchange_usable {
            bail!("the desktop worker stopped answering consistently and must be reloaded");
        }
        if self.pending.is_some() {
            bail!("a desktop generation request was made while another is still unanswered");
        }
        let recorder = performance::recorder();
        recorder.increment(Counter::GenerationRequests);
        let encoded = {
            let _span = performance::span(Phase::GenerationEncode);
            let mut encoded = authentication::PrivateBytes(Vec::new());
            serde_json::to_writer(&mut encoded, request).context("encode desktop request")?;
            encoded
        };
        if encoded.len() >= MAX_PROTOCOL_MESSAGE_BYTES {
            bail!("desktop request exceeded the exact protocol message limit");
        }
        recorder.count(Counter::GenerationRequestBytes, encoded.len() as u64);
        // Outer operation and session-protection deadlines keep their exact limits (the protection
        // window is a user promise), whereas an expired or near-expired display-trial
        // `response_deadline` gets `HELD_DEADLINE_FLOOR` so the exchange is not prematurely blamed
        // on the generation.
        let now = GENERATION_RESPONSE.now();
        let held = self
            .response_deadline
            .map(|held| held.max(now + HELD_DEADLINE_FLOOR));
        let outer = match (held, outer) {
            (Some(held), Some(outer)) => Some(held.min(outer)),
            (Some(held), None) => Some(held),
            (None, Some(outer)) => Some(outer),
            (None, None) => None,
        };
        let mut deadline = ExchangeDeadline::new(outer);
        let Some(input) = self.input.as_mut() else {
            self.exchange_usable = false;
            bail!("desktop generation request after its input was closed");
        };
        // Because the generation reads each request whole before answering and has answered all
        // earlier ones, the pipe is empty for ordinary requests and large ones block only on a
        // reading generation.
        let written = (|| {
            if self.held.as_ref().is_some_and(|held| held.discard) {
                let discard = serde_json::to_vec(&WireRequest::DiscardAnswer)?;
                write_protocol_line(input, &discard, &mut deadline)?;
                self.held.as_mut().expect("held discard").discard = false;
                recorder.count(Counter::GenerationRequestBytes, discard.len() as u64);
            }
            write_protocol_line(input, &encoded, &mut deadline)
        })()
        .context("write desktop generation request");
        if let Err(error) = written {
            self.exchange_usable = false;
            self.protection_interrupted = yielded_to_session_protection(&error);
            return Err(error);
        }
        Ok(deadline)
    }

    pub(super) fn pid(&self) -> u32 {
        self.process_id
            .expect("a desktop worker owns its process identity")
    }

    /// Returns the owned worker PID to bind dispatched work to this specific process (not its
    /// successor); recovery keeps ownership, `stop` releases it, and inert test workers return
    /// `None`.
    pub(super) fn worker_identity(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self
            .child
            .as_mut()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "desktop worker no longer owns its child",
                )
            })?
            .try_wait()?;
        if status.is_some() {
            if let Some(process_group) = self.process_group.take() {
                kill_child_process_group(process_group);
            }
        }
        Ok(status)
    }

    /// Stops the generation and waits a bounded time for request-pipe EOF exit before escalating to
    /// SIGKILL. Abandoned generations (pending or broken exchange) are retired immediately because
    /// they may be blocked writing an answer into a full pipe before reading EOF.
    pub(super) fn stop(&mut self) {
        self.runtime_exports.owner.take();
        let abandoned = self.pending.take().is_some() || !self.exchange_usable;
        self.exchange_usable = false;
        drop(self.input.take());
        let Some(child) = self.child.take() else {
            return;
        };
        let Some(process_group) = self.process_group.take() else {
            return;
        };
        if abandoned {
            kill_child_process_group(process_group);
        }
        stop_child_process_group(
            child,
            process_group,
            GENERATION_STOP_TIMEOUT,
            "desktop generation",
        );
    }

    pub(super) fn stop_for_recovery(&mut self) {
        self.runtime_exports.owner.take();
        self.pending = None;
        self.exchange_usable = false;
        drop(self.input.take());
        if let Some(process_group) = self.process_group {
            kill_child_process_group(process_group);
        }
    }
}

pub(super) fn accepted_generation_manifest(response: WireResponse) -> Result<GenerationManifest> {
    let manifest = match response {
        WireResponse::Hello { manifest } => manifest,
        WireResponse::Rejected { reason } => {
            let guidance = crate::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED;
            if reason == guidance {
                bail!("{reason}");
            }
            // An older generation may state only its version mismatch. Keep
            // that reason and supply the repair guidance on the broker side.
            bail!("desktop generation rejected the broker handshake: {reason}. {guidance}")
        }
        _ => bail!("desktop generation returned a non-handshake response to the broker hello"),
    };
    if manifest.contract_key != seeddesk_desktop_contract::current()
        || manifest.api_version != DESKTOP_API_VERSION
        || manifest.state_schema != DESKTOP_STATE_SCHEMA
    {
        bail!(
            "{}",
            crate::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED
        );
    }
    if manifest.build_id.is_empty() {
        bail!("desktop generation declares an empty build identity");
    }
    crate::desktop_protocol::validate_generation_recovery(&manifest.recovery_arguments)?;
    crate::desktop_protocol::validate_service_relay_launchers(&manifest)?;
    Ok(manifest)
}

impl Drop for DesktopWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Validates and records generation performance samples; out-of-bounds reports fail the exchange
/// (restarting the generation while keeping clients alive), and unknown names are rejected by the
/// recorder to bound snapshot size.
fn record_generation_samples(samples: &[GenerationSample]) -> Result<()> {
    validate_generation_samples(samples)
        .context("validate the performance samples a generation reported")?;
    performance::recorder().record_generation_samples(samples);
    Ok(())
}

/// States the theme a generation said it draws with in the performance
/// record. An answer that says nothing leaves the last report standing; the
/// recorder refuses a built-in name the record cannot hold.
fn record_theme(theme: Option<crate::desktop_protocol::ThemeTag>) {
    if let Some(theme) = theme {
        performance::recorder().report_theme(theme);
    }
}

/// Matches the default unprivileged /proc/sys/fs/pipe-max-size so ordinary messages do not block
/// the writer.
const PROTOCOL_PIPE_CAPACITY: i32 = 1024 * 1024;
/// The smallest capacity worth asking for once the kernel has refused larger
/// ones. Below a page the request stops meaning anything, and the exchange is
/// correct at every capacity, so this is where trying stops.
const MIN_PROTOCOL_PIPE_CAPACITY: i32 = 4096;
/// Per-read chunk size (64 KiB): cuts a typical 78 KB response from 20 polls/reads at page size to
/// 2 (~50% less transfer CPU), while staying below [`PROTOCOL_PIPE_CAPACITY`] so a full pipe
/// empties in a few reads.
const PROTOCOL_READ_CHUNK: usize = 64 * 1024;

/// Raises the pipe capacity (shared by both ends) toward `PROTOCOL_PIPE_CAPACITY`, halving on
/// refusal from `/proc/sys/fs/pipe-max-size` or `fs/pipe-user-pages-soft` and ignoring non-pipe
/// test descriptors since smaller pipes only cost extra scheduler handoffs.
pub(super) fn widen_protocol_pipe(descriptor: i32) -> i32 {
    let held = unsafe { libc::fcntl(descriptor, libc::F_GETPIPE_SZ) };
    let mut requested = PROTOCOL_PIPE_CAPACITY;
    while requested >= MIN_PROTOCOL_PIPE_CAPACITY && requested > held {
        let granted = unsafe { libc::fcntl(descriptor, libc::F_SETPIPE_SZ, requested) };
        if granted >= 0 {
            return granted;
        }
        requested /= 2;
    }
    held.max(0)
}

pub(super) fn set_nonblocking(descriptor: i32) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Debug)]
struct SessionProtectionInterrupt;
impl std::fmt::Display for SessionProtectionInterrupt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the generation exchange yielded to session protection")
    }
}
impl std::error::Error for SessionProtectionInterrupt {}

/// Whether `error` ended an exchange because session protection was asked for, rather than because
/// the generation failed.
pub(super) fn yielded_to_session_protection(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SessionProtectionInterrupt>().is_some()
}

/// silent_until resets on progress so huge valid responses (~82 MB) do not hit the 10s silence
/// timeout, while outer stays absolute.
#[derive(Clone, Copy)]
pub(super) struct ExchangeDeadline {
    outer: Option<Instant>,
    silent_until: Instant,
    ceiling: Instant,
}

/// However well an exchange is progressing, a desktop that cannot finish one
/// in this long is not answering the session's input.
pub(super) const GENERATION_EXCHANGE_CEILING: Duration = Duration::from_secs(60);

impl ExchangeDeadline {
    pub(super) fn new(outer: Option<Instant>) -> Self {
        let now = GENERATION_RESPONSE.now();
        Self {
            outer,
            silent_until: now + GENERATION_PROTOCOL_TIMEOUT,
            ceiling: now + GENERATION_EXCHANGE_CEILING,
        }
    }

    pub(super) fn expires_at(&self) -> Instant {
        let limit = self.silent_until.min(self.ceiling);
        self.outer.map_or(limit, |outer| outer.min(limit))
    }

    pub(super) fn shorten(&mut self, limit: Instant) {
        self.outer = Some(self.outer.map_or(limit, |outer| outer.min(limit)));
    }

    /// Bytes crossed the pipe, so the peer is alive and working.
    pub(super) fn progressed(&mut self) {
        self.silent_until = GENERATION_RESPONSE.deadline(GENERATION_PROTOCOL_TIMEOUT);
    }
}

fn poll_protocol_descriptor(
    descriptor: BorrowedFd<'_>,
    interest: seeddesk_wait::Interest,
    deadline: &ExchangeDeadline,
    operation: &str,
) -> Result<seeddesk_wait::Readiness> {
    let protection = super::power_service::SESSION_PROTECTION
        .wake()
        .context("watch for session protection")?;
    let bound = GENERATION_RESPONSE.until(deadline.expires_at());
    // A budget already spent here is the broker having been away from this
    // exchange, not the generation failing to answer inside it.
    let spent_before = seeddesk_wait::Bound::remaining(&bound).is_none();
    loop {
        if super::power_service::SESSION_PROTECTION.is_pending() {
            return Err(SessionProtectionInterrupt.into());
        }
        let watched = [
            (descriptor, interest),
            (protection.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        match seeddesk_wait::first_readiness(&watched, &bound)
            .with_context(|| format!("poll desktop generation {operation}"))?
        {
            Some((0, readiness)) => return Ok(readiness),
            // Protection was raised, or was raised and settled since this
            // thread last looked: the top of the loop says which.
            Some(_) => protection
                .clear()
                .context("take note of session protection")?,
            None => bail!(
                "desktop generation {operation} timed out{}; the pipe holds {}",
                if spent_before {
                    " before its first poll: the exchange's budget was spent before it began"
                } else {
                    ""
                },
                describe_pipe_fill(descriptor.as_raw_fd())
            ),
        }
    }
}

/// How full a protocol pipe is, for a timeout's explanation: `FIONREAD`
/// counts the bytes waiting in the pipe from either end, and the pipe's
/// capacity says whether a writer could have been blocked by it at all.
fn describe_pipe_fill(descriptor: i32) -> String {
    let mut queued: libc::c_int = 0;
    let fill = if unsafe { libc::ioctl(descriptor, libc::FIONREAD, &raw mut queued) } == 0 {
        queued.to_string()
    } else {
        "an unreadable count of".to_owned()
    };
    let capacity = unsafe { libc::fcntl(descriptor, libc::F_GETPIPE_SZ) };
    if capacity > 0 {
        format!("{fill} of {capacity} bytes")
    } else {
        format!("{fill} bytes")
    }
}

pub(super) fn write_protocol_line(
    input: &mut ChildStdin,
    encoded: &[u8],
    deadline: &mut ExchangeDeadline,
) -> Result<()> {
    set_nonblocking(input.as_raw_fd())
        .context("make desktop generation request pipe nonblocking")?;
    let mut written = 0;
    while written < encoded.len() + 1 {
        let readiness = poll_protocol_descriptor(
            input.as_fd(),
            seeddesk_wait::Interest::Writable,
            deadline,
            "request write",
        )?;
        if readiness.ended() {
            bail!("desktop generation closed its request pipe");
        }
        let remaining = &encoded[written.min(encoded.len())..];
        match input.write_vectored(&[
            std::io::IoSlice::new(remaining),
            std::io::IoSlice::new(b"\n"),
        ]) {
            Ok(0) => bail!("desktop generation request pipe accepted zero bytes"),
            Ok(count) => {
                written += count;
                deadline.progressed();
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error).context("write desktop generation request"),
        }
    }
    Ok(())
}

fn read_protocol_line(
    output: &mut ChildStdout,
    deadline: &mut ExchangeDeadline,
) -> Result<Vec<u8>> {
    let mut message = authentication::PrivateBytes(Vec::new());
    loop {
        let readiness = poll_protocol_descriptor(
            output.as_fd(),
            seeddesk_wait::Interest::Readable,
            deadline,
            "response read",
        )?;
        if readiness.ended() && !readiness.readable() {
            bail!("desktop generation closed its protocol pipe");
        }
        // Read directly into the PrivateBytes tail so sensitive response bytes exist in only one
        // wipe-on-drop buffer.
        let accumulated = message.len();
        message
            .write_all(&[0; PROTOCOL_READ_CHUNK])
            .context("grow private desktop response buffer")?;
        let count = match output.read(&mut message.0[accumulated..]) {
            Ok(count) => count,
            Err(error) => {
                authentication::zero_bytes(&mut message.0[accumulated..]);
                message.0.truncate(accumulated);
                // The response pipe is nonblocking, so the loop can be woken
                // by it without ever being held by it.
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) {
                    continue;
                }
                return Err(error).context("read desktop generation response");
            }
        };
        message.0.truncate(accumulated + count);
        if count == 0 {
            bail!("desktop generation exited before responding");
        }
        deadline.progressed();
        // Prior bytes hold no newline (a trailing newline returned earlier, any other bailed).
        // Rescanning the whole buffer per chunk is quadratic and cost 26 s (missing the 10 s
        // deadline) on an 81.7 MB 3-display background vs 0.2 s when scanning only new bytes.
        if message.len() > MAX_PROTOCOL_MESSAGE_BYTES {
            bail!("desktop generation response exceeded the exact protocol message limit");
        }
        if message.last() == Some(&b'\n') {
            message.pop();
            return Ok(std::mem::take(&mut message.0));
        }
        if message[accumulated..].contains(&b'\n') {
            bail!("desktop generation emitted multiple protocol responses at once");
        }
    }
}

pub(super) fn validate_xkb_policy(policy: &DesktopPolicy) -> Result<()> {
    validate_xkb_keyboard(&policy.keyboard)
}

/// Checks machine-level XKB validity beyond [`validate_keyboard_policy`]'s shape check by compiling
/// and discarding a keymap to catch missing layouts, variants, or models before the seat uses them.
pub(super) fn validate_xkb_keyboard(keyboard: &KeyboardPolicy) -> Result<()> {
    validate_keyboard_policy(keyboard)?;
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(
        &context,
        &keyboard.rules,
        &keyboard.model,
        &keyboard.layout,
        &keyboard.variant,
        Some(keyboard.options.clone()),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .context("xkbcommon rejected the generation keymap")?;
    Ok(())
}

/// Returns (delay, rate) as Smithay expects (unlike Wayland wire's rate, delay); rate 0 disables
/// repeat.
pub(super) fn wayland_repeat_info(policy: KeyRepeatPolicy) -> Result<(i32, i32)> {
    key_repeat_schedule(policy)?;
    match policy {
        KeyRepeatPolicy::Disabled => Ok((0, 0)),
        KeyRepeatPolicy::Enabled {
            delay_millis,
            rate_hz,
        } => Ok((
            i32::try_from(delay_millis).context("key repeat delay exceeds Wayland i32")?,
            i32::try_from(rate_hz).context("key repeat rate exceeds Wayland i32")?,
        )),
    }
}

pub(super) fn rgba_f32(rgba: [u8; 4]) -> [f32; 4] {
    rgba.map(|channel| f32::from(channel) / 255.0)
}

/// Converts scene-grid cursor spans to clipped device-pixel runs for the target output; an
/// off-output pointer yields empty runs, erasing any previously drawn cursor.
pub(super) fn collect_cursor_runs(
    pointer: crate::model::Point,
    grid: scene::OutputGrid,
    cursor: &[CursorSpan],
    runs: &mut Vec<ShellRun>,
) {
    runs.extend(cursor.iter().filter_map(|span| {
        let rectangle = scene::cursor_rect(pointer, grid, *span)?;
        Some(ShellRun {
            rectangle: SmithayRectangle::new(
                SmithayPoint::<i32, Physical>::from((rectangle.x, rectangle.y)),
                SmithaySize::<i32, Physical>::from((rectangle.width, rectangle.height)),
            ),
            rgba: rectangle.rgba,
        })
    }));
}

/// Resolves scene-grid solid and raster elements into front-to-back device-pixel runs clipped to
/// `grid`, because scanout pixel coverage depends on each drawing display.
pub(super) fn collect_scene_art(
    solids: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    grid: scene::OutputGrid,
    runs: &mut Vec<ShellRun>,
    raster_runs: &mut Vec<ShellRaster>,
) {
    let mut solid_index = 0;
    let push_solid = |element: &SolidSceneElement, runs: &mut Vec<ShellRun>| {
        let Some(rectangle) = scene::device_rect(element.rectangle, grid) else {
            return;
        };
        runs.push(ShellRun {
            rectangle: SmithayRectangle::new(
                SmithayPoint::<i32, Physical>::from((rectangle.x, rectangle.y)),
                SmithaySize::<i32, Physical>::from((rectangle.width, rectangle.height)),
            ),
            rgba: element.rgba,
        });
    };
    for raster in rasters {
        let insertion = usize::try_from(raster.solid_elements_before)
            .unwrap_or(solids.len())
            .min(solids.len());
        for solid in &solids[solid_index..insertion] {
            push_solid(solid, runs);
        }
        solid_index = insertion;
        let Some(rectangle) = scene::device_rect(raster.rectangle, grid) else {
            continue;
        };
        raster_runs.push(ShellRaster {
            solid_runs_before: runs.len(),
            rectangle: SmithayRectangle::new(
                SmithayPoint::<i32, Physical>::from((rectangle.x, rectangle.y)),
                SmithaySize::<i32, Physical>::from((rectangle.width, rectangle.height)),
            ),
            image: Arc::clone(&raster.image),
        });
    }
    for solid in &solids[solid_index..] {
        push_solid(solid, runs);
    }
}

/// One run's area in device pixels, in a width that no scene rectangle can
/// overflow.
pub(super) fn device_area(width: i32, height: i32) -> i64 {
    i64::from(width) * i64::from(height)
}

/// Selects the pointer coordinate paired with an event: motion and other events use `live` (keeping
/// drags under the cursor), while button presses keep their press position so clicks land where
/// pressed.
pub(super) fn agreed_desktop_pointer(
    event: &DesktopEvent,
    live: crate::model::Point,
) -> crate::model::Point {
    match event {
        DesktopEvent::PointerButton { position, .. } => *position,
        _ => live,
    }
}

/// Returns `Some(answered)` only when `answered != handed`; echoing `handed` means the generation
/// left the pointer alone, and applying it would overwrite mouse movement that occurred during the
/// round trip.
pub(super) fn generation_pointer_placement(
    handed: crate::model::Point,
    answered: crate::model::Point,
) -> Option<crate::model::Point> {
    (answered != handed).then_some(answered)
}

/// Reports whether `output` needs recomposing after a pointer move; the cursor is drawn only on the
/// output containing its hotspot, so other outputs are unchanged.
pub(super) fn output_shows_pointer_move(
    output: Rect,
    previous: crate::model::Point,
    current: crate::model::Point,
) -> bool {
    output.contains(previous) || output.contains(current)
}

#[cfg(test)]
pub(super) struct HeldStoreWrites {
    /// Set when a held write went ahead because nothing released it in time.
    pub(super) outlasted: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(test)]
impl DesktopStore {
    /// Blocks the store's first write until `release` fires/drops or `patience` elapses; timeout
    /// proceeds and sets [`HeldStoreWrites::outlasted`] so callers that wrongly wait fail instead
    /// of hanging.
    pub(super) fn hold_writes(
        &self,
        release: std::sync::mpsc::Receiver<()>,
        patience: Duration,
    ) -> HeldStoreWrites {
        let outlasted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let noted = std::sync::Arc::clone(&outlasted);
        let mut held = Some(release);
        let writer = DesktopStoreWriter::start_using(self.path.clone(), move |path, contents| {
            if let Some(release) = held.take() {
                if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    release.recv_timeout(patience)
                {
                    noted.store(true, std::sync::atomic::Ordering::Release);
                }
            }
            DesktopStore::write_contents(path, contents)
        });
        assert!(
            self.writer.set(writer).is_ok(),
            "the store had already written before its writes could be held"
        );
        HeldStoreWrites { outlasted }
    }
}

#[cfg(test)]
pub(super) fn output_scene_changed(
    previous: &[SolidSceneElement],
    scene: &[SolidSceneElement],
    output: Rect,
) -> bool {
    output_composition_changed(previous, &[], scene, &[], output)
}

pub(super) fn output_composition_changed(
    previous: &[SolidSceneElement],
    previous_rasters: &[RasterSceneElement],
    scene: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    output: Rect,
) -> bool {
    output_list_changed(previous, scene, output, |element| element.rectangle)
        || output_list_changed(previous_rasters, rasters, output, |element| {
            element.rectangle
        })
}

pub(super) fn output_decorative_overlay_changed(
    previous: &crate::desktop_protocol::DecorativeOverlay,
    current: &crate::desktop_protocol::DecorativeOverlay,
    output: Rect,
) -> bool {
    output_list_changed(&previous.elements, &current.elements, output, |element| {
        element.rectangle
    }) || output_list_changed(&previous.boxes, &current.boxes, output, |placed| {
        placed.value.drawn_extent()
    })
}

fn output_list_changed<T: PartialEq>(
    previous: &[T],
    current: &[T],
    output: Rect,
    rectangle: impl Fn(&T) -> crate::desktop_protocol::SceneRect,
) -> bool {
    let mut previous = previous
        .iter()
        .filter(|element| rectangle(element).intersects(output));
    let mut current = current
        .iter()
        .filter(|element| rectangle(element).intersects(output));
    loop {
        match (previous.next(), current.next()) {
            (None, None) => return false,
            (Some(previous), Some(current)) if previous == current => {}
            _ => return true,
        }
    }
}

#[cfg(test)]
mod exchange_tests {
    use super::*;

    #[test]
    fn stopping_an_unanswered_generation_does_not_wait_for_its_full_response_pipe() {
        seeddesk_test_seal::seal_test!();
        stop_a_generation_blocked_writing_its_answer(false);
    }

    #[test]
    fn stopping_a_generation_whose_answer_was_given_up_does_not_wait_for_its_full_response_pipe() {
        seeddesk_test_seal::seal_test!();
        stop_a_generation_blocked_writing_its_answer(true);
    }

    /// Tests stopping a generation blocked writing into a full response pipe; `give_up` models
    /// cases (session protection, timeout, broken read) where the broker already abandoned the
    /// answer beforehand.
    fn stop_a_generation_blocked_writing_its_answer(give_up: bool) {
        let clock_directory = tempfile::tempdir().unwrap();
        let _clock = crate::clock::harness::HarnessClock::install(clock_directory.path());
        let (response, writer) = std::io::pipe().unwrap();
        let capacity = unsafe { libc::fcntl(response.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
        assert!(capacity > 0, "create a deliberately small response pipe");
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                r#"IFS= read -r ignored || exit
printf '%s' "$SEEDDESK_TEST_RESPONSE_CHUNK"
printf R >&2
while :; do printf '%s' "$SEEDDESK_TEST_RESPONSE_CHUNK"; done
"#,
            ])
            .env(
                "SEEDDESK_TEST_RESPONSE_CHUNK",
                "a".repeat(capacity as usize),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let process = seeddesk_wait::Process::of_child(&child).unwrap();
        let mut ready = child.stderr.take().unwrap();
        let state = crate::compositor::generation_tests::keyed_desktop();
        let mut worker = DesktopWorker::for_wayland_test();
        worker.input = child.stdin.take();
        worker.output = ChildStdout::from(OwnedFd::from(response));
        worker.process_id = Some(child.id());
        worker.process_group = Some(child.id());
        worker.child = Some(child);
        worker.exchange_usable = true;
        worker.held = Some(HeldDesktop::of(&state));
        worker
            .send_event(&state, DesktopEvent::IdleInhibitorsChanged)
            .unwrap();
        // Model the event loop's separately owned readiness descriptor. Closing
        // only the worker's read end cannot release the blocked writer.
        let retained_reader = worker.response_descriptor().unwrap();
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
        assert!(
            seeddesk_wait::ready(&ready, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            })
            .unwrap()
        );
        let mut marker = [0];
        ready.read_exact(&mut marker).unwrap();
        assert_eq!(marker, *b"R");
        let mut queued = 0_i32;
        assert_eq!(
            unsafe { libc::ioctl(worker.output.as_raw_fd(), libc::FIONREAD, &raw mut queued) },
            0
        );
        assert_eq!(queued, capacity, "the response pipe must already be full");
        if give_up {
            assert!(worker.interrupt_for_protection());
            assert!(worker.pending_answer_deadline().is_none());
        }

        let (completed, completion) = seeddesk_wait::sync_channel(1).unwrap();
        let stopper = thread::spawn(move || {
            worker.stop();
            completed.send(()).unwrap();
            worker
        });
        let stopped = completion.recv_within(&|| seeddesk_test_seal::hang_guard::remaining(guard));
        let finished = matches!(stopped, Ok(Ok(Some(()))));
        if !finished {
            // A broken teardown must fail the assertion, not strand the test's
            // owned child or its stopping thread on a frozen watchdog.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    process.as_fd().as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                );
            }
        }
        let worker = stopper.join().unwrap();
        assert!(
            finished,
            "shutdown waited for an unread response: {stopped:?}"
        );
        assert!(worker.worker_identity().is_none());
        assert!(process.ended().unwrap());
        let mut unread = Vec::new();
        File::from(retained_reader)
            .read_to_end(&mut unread)
            .unwrap();
        assert_eq!(unread.len(), capacity as usize);
    }

    #[test]
    fn recovery_keeps_child_ownership_and_shutdown_keeps_diagnostic_identity() {
        for recover in [true, false] {
            // A real owned process, with no protocol work or scheduling
            // assumption: shutdown reaps it regardless of when it exits.
            let mut child = Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = child.id();
            let mut worker = DesktopWorker::for_wayland_test();
            worker.input = child.stdin.take();
            worker.output = child.stdout.take().unwrap();
            worker.child = Some(child);
            worker.process_id = Some(pid);
            worker.process_group = Some(pid);
            worker.exchange_usable = true;

            if recover {
                worker.stop_for_recovery();
                assert_eq!(worker.pid(), pid);
                assert_eq!(worker.worker_identity(), Some(pid));
                assert!(!worker.exchange_usable());
                // Either exit state is valid; querying it must remain safe
                // while the recovery loop waits for the failed child.
                worker.try_wait().unwrap();
            }
            worker.stop();
            // Failure logging still names the exact worker after shutdown,
            // while queries that need an owned child return an error.
            assert_eq!(worker.pid(), pid);
            assert_eq!(worker.worker_identity(), None);
            assert_eq!(
                worker.try_wait().unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
            assert!(!worker.exchange_usable());
            worker.stop_for_recovery();
            worker.stop();
            assert_eq!(worker.pid(), pid);
        }
    }

    #[test]
    fn a_partial_response_timeout_retires_the_ordered_desktop_exchange() {
        let response = serde_json::to_string(&WireResponse::Rejected {
            reason: "late response".to_owned(),
        })
        .unwrap();
        let split = response.find("\"reason\"").unwrap();
        let (prefix, suffix) = response.split_at(split);
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(
                r#"IFS= read -r ignored
printf '%s' "$SEEDDESK_TEST_RESPONSE_PREFIX"
/usr/bin/sleep 2
printf '%s\n' "$SEEDDESK_TEST_RESPONSE_SUFFIX"
IFS= read -r ignored
"#,
            )
            .env("SEEDDESK_TEST_RESPONSE_PREFIX", prefix)
            .env("SEEDDESK_TEST_RESPONSE_SUFFIX", suffix)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let process_group = child.id();
        let mut worker = DesktopWorker {
            child: Some(child),
            process_id: Some(process_group),
            process_group: Some(process_group),
            input: Some(input),
            output,
            exchange_usable: true,
            held: None,
            pending: None,
            response_deadline: None,
            protection_interrupted: false,
            doorbell: None,
            export_refusal: None,
            restored_keyboard: None,
            clipboard_history: None,
            restored_text_input: None,
            runtime_exports: WorkerRuntimeExports::default(),
            manifest: GenerationManifest {
                contract_key: seeddesk_desktop_contract::current(),
                repository_application_launcher: None,
                service_relay_launcher_artifacts: Vec::new(),
                recovery_arguments: None,
                api_version: DESKTOP_API_VERSION,
                state_schema: DESKTOP_STATE_SCHEMA,
                build_id: "test".to_owned(),
                policy: DesktopPolicy::default(),
                input_interest: InputInterest::default(),
                repository_application_environment: BTreeMap::new(),
                applications: Vec::new(),
            },
            path: PathBuf::from("/unused-test-desktop"),
        };
        let request = WireRequest::Hello {
            api_version: DESKTOP_API_VERSION,
            session_home: "/home/test".to_owned(),
            session_user: "test".to_owned(),
            seeddesk_checkout: None,
        };

        let deadline =
            OperationDeadline::after(Duration::from_secs(1), "partial desktop response test");
        let first_error = worker
            .request_with_deadline(&request, Some(&deadline))
            .unwrap_err();
        assert!(
            format!("{first_error:#}").contains("response read timed out"),
            "unexpected first error: {first_error:#}"
        );
        assert!(!worker.exchange_usable());

        let retry_error = worker.request(&request).unwrap_err();
        assert_eq!(
            retry_error.to_string(),
            "the desktop worker stopped answering consistently and must be reloaded"
        );
    }

    #[test]
    fn widening_something_that_is_not_a_pipe_changes_nothing() {
        let device = std::fs::File::open("/dev/null").expect("/dev/null is readable");
        assert_eq!(widen_protocol_pipe(device.as_raw_fd()), 0);
    }

    /// 256 KiB test response: above the 64 KiB default pipe buffer and below 1 MiB
    /// [`PROTOCOL_PIPE_CAPACITY`], so a widened pipe accepts it whole and an unwidened one blocks.
    const WHOLE_RESPONSE_BYTES: usize = 256 * 1024;

    /// Verifies the child writes a 256 KiB response and exits before the broker reads (avoiding a
    /// 64 KiB pipe `write` block), draining afterwards so failures assert instead of hanging.
    #[test]
    fn a_widened_pipe_takes_a_whole_response_before_the_broker_reads_it() {
        const FILLER: &str = "response-filler";
        let response = serde_json::to_string(&WireResponse::Rejected {
            reason: FILLER.to_owned(),
        })
        .unwrap();
        let (prefix, suffix) = response.split_once(FILLER).unwrap();
        // One environment variable is bounded to 128 KiB, so the body is a
        // chunk the producer repeats rather than the whole answer.
        let chunk = WHOLE_RESPONSE_BYTES / 8;
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(
                r#"IFS= read -r ignored
printf '%s' "$SEEDDESK_TEST_RESPONSE_PREFIX"
written=0
while [ "$written" -lt 8 ]; do
  printf '%s' "$SEEDDESK_TEST_RESPONSE_CHUNK"
  written=$((written + 1))
done
printf '%s\n' "$SEEDDESK_TEST_RESPONSE_SUFFIX"
"#,
            )
            .env("SEEDDESK_TEST_RESPONSE_PREFIX", prefix)
            .env("SEEDDESK_TEST_RESPONSE_SUFFIX", suffix)
            .env("SEEDDESK_TEST_RESPONSE_CHUNK", "a".repeat(chunk))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let granted = widen_protocol_pipe(output.as_raw_fd());
        assert_eq!(
            granted,
            unsafe { libc::fcntl(output.as_raw_fd(), libc::F_GETPIPE_SZ) },
            "the answer must be the capacity the pipe really has"
        );

        input.write_all(b"go\n").unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
        let exited = seeddesk_wait::child_exit(&mut child, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
        .is_some();
        // Gated on `granted > WHOLE_RESPONSE_BYTES` because a host `pipe-max-size` below that size
        // is valid and still executes the exchange correctly.
        if granted as usize > WHOLE_RESPONSE_BYTES {
            assert!(
                exited,
                "a generation must hand over a {WHOLE_RESPONSE_BYTES} byte response into a \
                 {granted} byte pipe without waiting for a reader"
            );
        }
        let line = read_protocol_line(&mut output, &mut ExchangeDeadline::new(None))
            .expect("the response must still read back whole");
        match serde_json::from_slice(&line).unwrap() {
            WireResponse::Rejected { reason } => assert_eq!(reason.len(), WHOLE_RESPONSE_BYTES),
            other => panic!("unexpected response: {other:?}"),
        }
        drop(input);
        let _ = child.wait();
    }

    /// Test helper mirroring quiet-stream operations by sending an event and awaiting its answer on
    /// the nonblocking response pipe.
    fn exchange_event(
        worker: &mut DesktopWorker,
        state: &DesktopState,
        event: DesktopEvent,
    ) -> Result<()> {
        set_nonblocking(worker.output.as_raw_fd()).unwrap();
        worker.send_event(state, event)?;
        worker
            .wait_answer(GENERATION_RESPONSE.deadline(Duration::from_secs(60)))
            .map(|_| ())
    }

    /// Delta requests leave the generation's state unknown if written without an answer, so an
    /// unfinished exchange must retire the stream rather than guess.
    #[test]
    fn an_exchange_that_never_finished_retires_the_stream() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("IFS= read -r ignored\n/usr/bin/sleep 30\n")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let process_group = child.id();
        let mut worker = DesktopWorker {
            child: Some(child),
            process_id: Some(process_group),
            process_group: Some(process_group),
            input: Some(input),
            output,
            exchange_usable: true,
            held: Some(HeldDesktop::of(
                &crate::compositor::generation_tests::keyed_desktop(),
            )),
            pending: None,
            response_deadline: None,
            protection_interrupted: false,
            doorbell: None,
            export_refusal: None,
            restored_keyboard: None,
            clipboard_history: None,
            restored_text_input: None,
            runtime_exports: WorkerRuntimeExports::default(),
            manifest: GenerationManifest {
                contract_key: seeddesk_desktop_contract::current(),
                repository_application_launcher: None,
                service_relay_launcher_artifacts: Vec::new(),
                recovery_arguments: None,
                api_version: DESKTOP_API_VERSION,
                state_schema: DESKTOP_STATE_SCHEMA,
                build_id: "test".to_owned(),
                policy: DesktopPolicy::default(),
                input_interest: InputInterest::default(),
                repository_application_environment: BTreeMap::new(),
                applications: Vec::new(),
            },
            path: PathBuf::from("/unused-test-desktop"),
        };
        worker.response_deadline = Some(GENERATION_RESPONSE.deadline(Duration::from_millis(200)));
        let error = exchange_event(
            &mut worker,
            &crate::compositor::generation_tests::keyed_desktop(),
            DesktopEvent::IdleInhibitorsChanged,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("response read timed out"),
            "unexpected error: {error:#}"
        );
        assert!(
            !worker.exchange_usable(),
            "a generation that never answered must never be asked again on that stream"
        );
    }

    /// An exchange starting after a display trial's clock already expired receives
    /// `HELD_DEADLINE_FLOOR` so it runs at least one poll instead of failing immediately and
    /// blaming the generation.
    #[test]
    fn an_exchange_begun_after_the_held_deadline_still_gets_the_floor() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("IFS= read -r ignored\n/usr/bin/sleep 30\n")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let process_group = child.id();
        let mut worker = DesktopWorker {
            child: Some(child),
            process_id: Some(process_group),
            process_group: Some(process_group),
            input: Some(input),
            output,
            exchange_usable: true,
            held: Some(HeldDesktop::of(
                &crate::compositor::generation_tests::keyed_desktop(),
            )),
            pending: None,
            response_deadline: Some(GENERATION_RESPONSE.now() - Duration::from_secs(1)),
            protection_interrupted: false,
            doorbell: None,
            export_refusal: None,
            restored_keyboard: None,
            clipboard_history: None,
            restored_text_input: None,
            runtime_exports: WorkerRuntimeExports::default(),
            manifest: GenerationManifest {
                contract_key: seeddesk_desktop_contract::current(),
                repository_application_launcher: None,
                service_relay_launcher_artifacts: Vec::new(),
                recovery_arguments: None,
                api_version: DESKTOP_API_VERSION,
                state_schema: DESKTOP_STATE_SCHEMA,
                build_id: "test".to_owned(),
                policy: DesktopPolicy::default(),
                input_interest: InputInterest::default(),
                repository_application_environment: BTreeMap::new(),
                applications: Vec::new(),
            },
            path: PathBuf::from("/unused-test-desktop"),
        };
        let started = GENERATION_RESPONSE.now();
        let error = exchange_event(
            &mut worker,
            &crate::compositor::generation_tests::keyed_desktop(),
            DesktopEvent::IdleInhibitorsChanged,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("response read timed out"),
            "the request must be written and waited for: {message}"
        );
        assert!(
            !message.contains("before its first poll"),
            "a passed held deadline must not refuse the exchange outright: {message}"
        );
        assert!(
            GENERATION_RESPONSE.since(started) >= HELD_DEADLINE_FLOOR,
            "the exchange must be given the floor before it is failed"
        );
    }

    /// 80 MiB test size reflects real traffic: an image background across 3 displays composes 61.3
    /// MB RGBA (81.7 MB base64).
    const HUGE_RESPONSE_CHUNK_BYTES: usize = 64 * 1024;
    const HUGE_RESPONSE_CHUNKS: usize = 1280;

    /// Relies on [`GENERATION_PROTOCOL_TIMEOUT`] rather than a separate timing assertion: scanning
    /// only new bytes takes ~0.2 s vs 26 s for quadratic rescanning, placing pass and failure two
    /// orders of magnitude apart.
    #[test]
    fn a_response_far_larger_than_the_pipe_buffer_arrives_inside_the_protocol_deadline() {
        const FILLER: &str = "response-filler";
        let response = serde_json::to_string(&WireResponse::Rejected {
            reason: FILLER.to_owned(),
        })
        .unwrap();
        let (prefix, suffix) = response.split_once(FILLER).unwrap();
        // Repeats a single 64 KiB chunk because a single environment variable is capped at 128 KiB
        // and this bounds producer memory.
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(
                r#"IFS= read -r ignored
printf '%s' "$SEEDDESK_TEST_RESPONSE_PREFIX"
written=0
while [ "$written" -lt "$SEEDDESK_TEST_RESPONSE_CHUNKS" ]; do
  printf '%s' "$SEEDDESK_TEST_RESPONSE_CHUNK"
  written=$((written + 1))
done
printf '%s\n' "$SEEDDESK_TEST_RESPONSE_SUFFIX"
IFS= read -r ignored
"#,
            )
            .env("SEEDDESK_TEST_RESPONSE_PREFIX", prefix)
            .env("SEEDDESK_TEST_RESPONSE_SUFFIX", suffix)
            .env(
                "SEEDDESK_TEST_RESPONSE_CHUNK",
                "a".repeat(HUGE_RESPONSE_CHUNK_BYTES),
            )
            .env(
                "SEEDDESK_TEST_RESPONSE_CHUNKS",
                HUGE_RESPONSE_CHUNKS.to_string(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let process_group = child.id();
        let mut worker = DesktopWorker {
            child: Some(child),
            process_id: Some(process_group),
            process_group: Some(process_group),
            input: Some(input),
            output,
            exchange_usable: true,
            held: None,
            pending: None,
            response_deadline: None,
            protection_interrupted: false,
            doorbell: None,
            export_refusal: None,
            restored_keyboard: None,
            clipboard_history: None,
            restored_text_input: None,
            runtime_exports: WorkerRuntimeExports::default(),
            manifest: GenerationManifest {
                contract_key: seeddesk_desktop_contract::current(),
                repository_application_launcher: None,
                service_relay_launcher_artifacts: Vec::new(),
                recovery_arguments: None,
                api_version: DESKTOP_API_VERSION,
                state_schema: DESKTOP_STATE_SCHEMA,
                build_id: "test".to_owned(),
                policy: DesktopPolicy::default(),
                input_interest: InputInterest::default(),
                repository_application_environment: BTreeMap::new(),
                applications: Vec::new(),
            },
            path: PathBuf::from("/unused-test-desktop"),
        };

        let answer = worker
            .request(&WireRequest::Hello {
                api_version: DESKTOP_API_VERSION,
                session_home: "/home/test".to_owned(),
                session_user: "test".to_owned(),
                seeddesk_checkout: None,
            })
            .expect("a large response must arrive inside the protocol deadline");
        match answer {
            WireResponse::Rejected { reason } => assert_eq!(
                reason.len(),
                HUGE_RESPONSE_CHUNK_BYTES * HUGE_RESPONSE_CHUNKS
            ),
            other => panic!("unexpected response: {other:?}"),
        }
        assert!(worker.exchange_usable());
    }
}

#[cfg(test)]
mod preference_write_tests {
    use super::*;

    #[test]
    fn frozen_display_transaction_refuses_untagged_automatic_and_explicit_writes() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(directory.path());
        for trigger in [
            PreferenceWriteTrigger::Changed,
            PreferenceWriteTrigger::Explicit(None),
        ] {
            let mut prepared = PreparedPreferenceWrite::untagged();
            assert!(prepared.save(&store, trigger, false).is_err());
            assert!(store.writer.get().is_none());
            assert!(!store.path.exists());
        }
        let request = PersistentWriteId::allocate();
        let value = serde_json::json!({"unrelated": true});
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &value).unwrap();
        prepared.reserve(&store).unwrap();
        prepared.adopted(&store, false);
        assert!(prepared
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                false
            )
            .is_err());
        let results = store.saved();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].request, Some(request));
        assert_eq!(results[0].state, value);
        assert!(results[0].error.is_some());
        store.acknowledge_saved(&results[0]).unwrap();
        assert!(store.saved().is_empty());
        assert!(!store.path.exists());
    }

    fn store(directory: &Path) -> DesktopStore {
        DesktopStore {
            path: directory.join("desktop.json"),
            contents: DesktopStoreContents {
                schema: DESKTOP_STORE_SCHEMA,
                generation: serde_json::json!({"choice":"initial"}),
                ..DesktopStoreContents::default()
            },
            writer: std::sync::OnceLock::new(),
            load: DesktopStoreLoad::Missing,
            touched_displays: Default::default(),
            load_notice_pending: false,
            pending_read: None,
            pending_recovery: None,
            recovery_notice_base: None,
        }
    }

    fn tagged(request: PersistentWriteId) -> DesktopAction {
        DesktopAction::SavePersistentState {
            request: Some(request),
        }
    }

    fn submit(store: &mut DesktopStore, request: PersistentWriteId, value: serde_json::Value) {
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &value).unwrap();
        let changed = store.contents.generation != value;
        prepared.reserve(store).unwrap();
        prepared.adopted(store, true);
        store.contents.generation = value;
        if changed {
            prepared
                .save(store, PreferenceWriteTrigger::Changed, true)
                .unwrap();
        }
        prepared
            .save(store, PreferenceWriteTrigger::Explicit(Some(request)), true)
            .unwrap();
    }

    #[test]
    fn unreadable_settings_never_reach_either_writer_and_keep_exact_tagged_failure() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        for case in 0..8 {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("desktop.json");
            match case {
                0 => seeddesk_atomic_file::write(&path, b"broken JSON").unwrap(),
                1 => seeddesk_atomic_file::write(&path, br#"{"schema":2,"displays":[]}"#).unwrap(),
                2 => seeddesk_atomic_file::write(&path, br#"{"schema":99,"future":true}"#).unwrap(),
                3 => fs::create_dir(&path).unwrap(),
                4 => std::os::unix::fs::symlink("missing-original", &path).unwrap(),
                5 => {
                    let replacing = seeddesk_atomic_file::Replacing::create(&path).unwrap();
                    replacing
                        .file()
                        .set_len(MAX_DESKTOP_STORE_BYTES + 1)
                        .unwrap();
                    replacing.commit().unwrap();
                }
                _ => seeddesk_atomic_file::write(&path, b"original bytes").unwrap(),
            }
            let bytes = fs::read(&path).ok();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let before = fs::read_dir(directory.path()).unwrap().count();
            let load = match case {
                6 => read_desktop_store_using(&path, |_| {
                    Err(io::Error::from_raw_os_error(libc::EACCES))
                }),
                7 => read_desktop_store_using(&path, |_| {
                    Ok(vec![0; MAX_DESKTOP_STORE_BYTES as usize + 1])
                }),
                _ => read_desktop_store(&path),
            };
            assert!(
                matches!(load, DesktopStoreLoad::Unreadable(_)),
                "{case}: {load:?}"
            );
            let mut store = DesktopStore::from_load(path.clone(), load);
            let writes = Arc::new(AtomicUsize::new(0));
            let count = writes.clone();
            store
                .writer
                .set(DesktopStoreWriter::start_using(
                    path.clone(),
                    move |_, _| {
                        count.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    },
                ))
                .unwrap();
            store.contents.generation = serde_json::json!({"session_edit":true});
            assert_eq!(store.save_later().unwrap_err().to_string(), UNREADABLE_SAVE);
            assert!(store
                .save_with_receipt(|| panic!("blocked receipt called its callback"))
                .is_err());
            let request = PersistentWriteId::allocate();
            let mut prepared =
                PreparedPreferenceWrite::prepare(&tagged(request), &store.contents.generation)
                    .unwrap();
            prepared.reserve(&store).unwrap();
            prepared.adopted(&store, true);
            assert!(prepared
                .save(
                    &store,
                    PreferenceWriteTrigger::Explicit(Some(request)),
                    true
                )
                .is_err());
            let results = store.saved();
            assert_eq!(results.len(), 2);
            assert_eq!(
                results[1],
                DesktopStoreResult {
                    request: Some(request),
                    state: store.contents.generation.clone(),
                    error: Some(UNREADABLE_SAVE.into())
                }
            );
            assert_eq!(writes.load(Ordering::SeqCst), 0);
            assert_eq!(fs::read(&path).ok(), bytes);
            let after = fs::symlink_metadata(&path).unwrap();
            assert_eq!(after.file_type(), metadata.file_type());
            assert_eq!(after.ino(), metadata.ino());
            assert_eq!(
                fs::read_dir(directory.path()).unwrap().count(),
                before,
                "a temporary replacement was left"
            );
        }
    }

    #[test]
    fn settings_load_classifies_absence_success_and_system_error_without_code() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("desktop.json");
        assert_eq!(read_desktop_store(&path), DesktopStoreLoad::Missing);
        let contents = DesktopStoreContents {
            schema: DESKTOP_STORE_SCHEMA,
            generation: serde_json::json!({"kept":true}),
            ..Default::default()
        };
        DesktopStore::write_contents(&path, &contents).unwrap();
        assert_eq!(
            read_desktop_store(&path),
            DesktopStoreLoad::Loaded(contents)
        );
        let DesktopStoreLoad::Unreadable(reason) =
            read_desktop_store_using(&path, |_| Err(io::Error::from_raw_os_error(libc::EACCES)))
        else {
            panic!("read error accepted")
        };
        assert!(reason.starts_with("The file could not be opened: "));
        assert!(!reason.contains("os error"));
    }

    #[test]
    fn readable_retry_stays_read_only_until_validated_and_saves_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let directory = tempfile::tempdir().unwrap();
        let mut store = DesktopStore::from_load(
            directory.path().join("desktop.json"),
            DesktopStoreLoad::Unreadable("The file is damaged.".into()),
        );
        let writes = Arc::new(AtomicUsize::new(0));
        let count = writes.clone();
        store
            .writer
            .set(DesktopStoreWriter::start_using(
                store.path.clone(),
                move |path, contents| {
                    count.fetch_add(1, Ordering::SeqCst);
                    DesktopStore::write_contents(path, contents)
                },
            ))
            .unwrap();
        store.contents.generation = serde_json::json!({"mine":true});
        let loaded = DesktopStoreContents {
            schema: DESKTOP_STORE_SCHEMA,
            generation: serde_json::json!({"file":true}),
            ..Default::default()
        };
        assert_eq!(
            store.stage_recovery(DesktopStoreLoad::Loaded(loaded.clone())),
            Some(loaded.generation)
        );
        assert!(store.writable().is_err());
        let action = DesktopAction::Batch {
            actions: vec![
                DesktopAction::FinishPersistentStateRead { accepted: true },
                DesktopAction::SavePersistentState { request: None },
            ],
        };
        let mut prepared =
            PreparedPreferenceWrite::prepare(&action, &store.contents.generation).unwrap();
        let merged = serde_json::json!({"mine":true,"file":true});
        prepared.commit_recovery(&mut store, &merged);
        assert_eq!(store.contents.generation, merged, "the committed recovery saves the merged generation even when ordinary trial persistence is held");
        prepared.adopted(&store, true);
        assert!(store.writable().is_ok());
        prepared
            .save(&store, PreferenceWriteTrigger::Changed, true)
            .unwrap();
        prepared
            .save(&store, PreferenceWriteTrigger::Explicit(None), true)
            .unwrap();
        // Recovery disables Retry; a private ordered reader fences this writer
        // without admitting another user Retry or adding a second save.
        store.retry_read(|| {}).unwrap();
        assert!(store.pending_read.is_none());
        let (reply, receipt) = std::sync::mpsc::channel();
        store
            .writer()
            .sender
            .as_ref()
            .unwrap()
            .try_send(DesktopStoreOperation::Read {
                reply,
                written: Box::new(|| {}),
            })
            .unwrap();
        assert_eq!(
            receipt.recv().unwrap(),
            DesktopStoreLoad::Loaded(store.contents.clone())
        );
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert_eq!(store.saved().len(), 1);
    }

    #[test]
    fn retry_admission_and_reader_failure_keep_the_original_unreadability() {
        let directory = tempfile::tempdir().unwrap();
        let reason = "The file was written by a newer SeedDesk.".to_owned();
        let mut store = DesktopStore::from_load(
            directory.path().join("desktop.json"),
            DesktopStoreLoad::Unreadable(reason.clone()),
        );
        let (sender, receipt) = std::sync::mpsc::channel();
        store.pending_read = Some(receipt);
        store
            .retry_read(|| panic!("a second pending read was admitted"))
            .unwrap();
        drop(sender);
        assert!(store.completed_read().is_none());
        assert_eq!(store.load, DesktopStoreLoad::Unreadable(reason.clone()));
        let file = DesktopStoreContents {
            schema: DESKTOP_STORE_SCHEMA,
            generation: serde_json::json!({"file":true}),
            ..Default::default()
        };
        store.stage_recovery(DesktopStoreLoad::Loaded(file));
        assert_eq!(store.load, DesktopStoreLoad::Unreadable(reason.clone()));
        store
            .retry_read(|| panic!("a read during recovery was admitted"))
            .unwrap();
        assert!(store.pending_read.is_none());
        store.load_notice_pending = true;
        assert!(
            store
                .take_load_notice(&serde_json::json!({"edited":true}))
                .is_none(),
            "a staged recovery cannot redeliver a stale notice"
        );
        store.generation_restored();
        assert!(store.pending_recovery.is_none());
        assert!(store.load_notice_pending);
        assert_eq!(store.load, DesktopStoreLoad::Unreadable(reason));
        store.recover(DesktopStoreLoad::Missing);
        store
            .retry_read(|| panic!("a read after recovery was admitted"))
            .unwrap();
        assert!(store.pending_read.is_none());
    }

    #[test]
    fn changed_and_unchanged_tagged_requests_each_produce_one_actual_write() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let first = PersistentWriteId::allocate();
        let retry = PersistentWriteId::allocate();
        let value = serde_json::json!({"choice":"same"});
        submit(&mut store, first, value.clone());
        submit(&mut store, retry, value.clone());
        store.save().unwrap(); // The synchronous display path is an ordered fence.
        assert_eq!(
            store.saved(),
            vec![
                DesktopStoreResult {
                    request: Some(first),
                    state: value.clone(),
                    error: None,
                },
                DesktopStoreResult {
                    request: Some(retry),
                    state: value,
                    error: None,
                },
            ]
        );
        assert_eq!(
            read_desktop_store(&store.path).into_contents(),
            store.contents
        );
    }

    #[test]
    fn exact_identities_survive_aba_and_an_intervening_unrelated_write_in_fifo_order() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let a = serde_json::json!({"choice":"a"});
        let b = serde_json::json!({"choice":"b"});
        let other = serde_json::json!({"choice":"a", "other_setting":true});
        let first = PersistentWriteId::allocate();
        let second = PersistentWriteId::allocate();
        let third = PersistentWriteId::allocate();
        submit(&mut store, first, a.clone());
        store.contents.generation = other.clone();
        store.save_later().unwrap();
        submit(&mut store, second, b.clone());
        submit(&mut store, third, a.clone());
        store.save().unwrap();
        let results = store.saved();
        let actual = results
            .iter()
            .map(|result| (result.request, result.state.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            vec![
                (Some(first), a.clone()),
                (None, other),
                (Some(second), b),
                (Some(third), a),
            ]
        );
        assert!(results.iter().all(|result| result.error.is_none()));
    }

    #[test]
    fn rejected_batches_never_adopt_or_create_a_writer() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(directory.path());
        let before = store.contents.clone();
        let first = PersistentWriteId::allocate();
        let second = PersistentWriteId::allocate();
        let invalid = [
            DesktopAction::Batch {
                actions: vec![tagged(first), tagged(first)],
            },
            DesktopAction::Batch {
                actions: vec![tagged(first), tagged(second)],
            },
            DesktopAction::Batch {
                actions: vec![
                    tagged(first),
                    DesktopAction::SavePersistentState { request: None },
                ],
            },
            DesktopAction::Batch {
                actions: vec![DesktopAction::Batch {
                    actions: vec![tagged(first)],
                }],
            },
            DesktopAction::Batch {
                actions: vec![tagged(first); MAX_DESKTOP_ACTIONS + 1],
            },
        ];
        for action in invalid {
            let result = PreparedPreferenceWrite::prepare(&action, &serde_json::json!("new"));
            assert!(result.is_err());
            assert_eq!(store.contents, before);
            assert!(store.writer.get().is_none());
            assert!(!store.path.exists());
        }
    }

    #[test]
    fn pre_adoption_refusal_retires_the_tag_without_a_write_or_later_action_retry() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(directory.path());
        for reason in ["lock transition refused", "held frame preparation refused"] {
            let request = PersistentWriteId::allocate();
            let value = serde_json::json!({"unadopted":true});
            let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &value).unwrap();
            prepared.reserve(&store).unwrap();
            prepared.reject(&store, reason);
            prepared
                .save(
                    &store,
                    PreferenceWriteTrigger::Explicit(Some(request)),
                    true,
                )
                .unwrap();
            assert_eq!(
                store.saved(),
                vec![DesktopStoreResult {
                    request: Some(request),
                    state: value,
                    error: Some(reason.to_owned()),
                }]
            );
            for result in store.saved() {
                store.acknowledge_saved(&result).unwrap();
            }
            assert!(!store.path.exists());
        }
    }

    #[test]
    fn adoption_time_suppression_cannot_be_revived_by_a_later_action() {
        let directory = tempfile::tempdir().unwrap();
        for changed in [false, true] {
            let mut store = store(directory.path());
            let requested = if changed {
                serde_json::json!({"choice":"new"})
            } else {
                store.contents.generation.clone()
            };
            let request = PersistentWriteId::allocate();
            let mut prepared =
                PreparedPreferenceWrite::prepare(&tagged(request), &requested).unwrap();
            prepared.reserve(&store).unwrap();
            // The response arrived during a display trial. Neither a changed
            // state nor an unchanged key answer may defer this admission fact.
            prepared.adopted(&store, false);
            // A later action resolves the trial and saves this same snapshot.
            // That untagged display write must not revive the suppressed tag.
            store.contents.generation = requested.clone();
            store.save().unwrap();
            prepared
                .save(
                    &store,
                    PreferenceWriteTrigger::Explicit(Some(request)),
                    true,
                )
                .unwrap();
            store.save().unwrap(); // Fence any incorrectly enqueued marker write.
            let results = store.saved();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].request, Some(request));
            assert_eq!(results[0].state, requested);
            assert!(results[0].error.is_some());
            assert_eq!(
                read_desktop_store(&store.path).into_contents(),
                store.contents
            );
        }
    }

    #[test]
    fn suppression_or_another_snapshot_cannot_save_old_contents_under_the_prepared_tag() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        store.save().unwrap();
        let before = fs::read(&store.path).unwrap();
        let requested = serde_json::json!({"choice":"requested"});
        for (adopted, allowed, actual) in [
            (false, true, requested.clone()),
            (true, false, requested.clone()),
            (true, true, serde_json::json!({"choice":"other"})),
        ] {
            let request = PersistentWriteId::allocate();
            let mut prepared =
                PreparedPreferenceWrite::prepare(&tagged(request), &requested).unwrap();
            prepared.reserve(&store).unwrap();
            if adopted {
                prepared.adopted(&store, true);
            }
            store.contents.generation = actual;
            let result = prepared.save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                allowed,
            );
            assert!(result.is_err());
            let results = store.saved();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].request, Some(request));
            assert_eq!(results[0].state, requested);
            assert!(results[0].error.is_some());
            assert_eq!(fs::read(&store.path).unwrap(), before);
            store.acknowledge_saved(&results[0]).unwrap();
        }
    }

    #[test]
    fn full_actual_queue_reports_the_tag_once_and_does_not_retry_its_explicit_action() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        // The release sender drops before the store on every panic path, so
        // the actual writer can always drain and join during cleanup.
        let (release, held) = std::sync::mpsc::channel();
        let (started, entered) = std::sync::mpsc::channel();
        let mut pause = Some(held);
        let writer = DesktopStoreWriter::start_using(store.path.clone(), move |path, contents| {
            if let Some(held) = pause.take() {
                let _ = started.send(());
                let _ = held.recv();
            }
            DesktopStore::write_contents(path, contents)
        });
        store.writer.set(writer).unwrap();
        store.save_later().unwrap();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        for index in 0..16 {
            store.contents.generation = serde_json::json!({"queued":index});
            store.save_later().unwrap();
        }
        let request = PersistentWriteId::allocate();
        let value = serde_json::json!({"choice":"not_queued"});
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &value).unwrap();
        prepared.reserve(&store).unwrap();
        prepared.adopted(&store, true);
        store.contents.generation = value.clone();
        assert!(prepared
            .save(&store, PreferenceWriteTrigger::Changed, true)
            .is_err());
        prepared
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                true,
            )
            .unwrap();
        let failures = store.saved();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].request, Some(request));
        assert_eq!(failures[0].state, value);
        assert!(failures[0].error.is_some());
        release.send(()).unwrap();
        let results = store.writer().results.lock().unwrap();
        for _ in 0..17 {
            let result = results.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(result.request, None);
            assert!(result.error.is_none());
        }
        assert!(results.try_recv().is_err());
        assert_eq!(
            read_desktop_store(&store.path).into_contents().generation,
            serde_json::json!({"queued":15})
        );
    }

    #[test]
    fn stopped_writer_reports_the_actual_rejected_request() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        store.save().unwrap();
        let before = fs::read(&store.path).unwrap();
        let writer = store.writer.get_mut().unwrap();
        writer.sender.take();
        writer.thread.take().unwrap().join().unwrap();
        let request = PersistentWriteId::allocate();
        let mut prepared =
            PreparedPreferenceWrite::prepare(&tagged(request), &store.contents.generation).unwrap();
        prepared.reserve(&store).unwrap();
        prepared.adopted(&store, true);
        assert!(prepared
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                true
            )
            .is_err());
        let results = store.saved();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].request, Some(request));
        assert!(results[0].error.is_some());
        assert_eq!(fs::read(&store.path).unwrap(), before);
    }

    #[test]
    fn actual_disk_failure_keeps_the_tag_and_does_not_clobber_the_existing_store() {
        let directory = tempfile::tempdir().unwrap();
        let original = store(directory.path());
        original.save().unwrap();
        let before = fs::read(&original.path).unwrap();
        let mut failed = store(&original.path); // A file cannot be a parent, even under root.
        let request = PersistentWriteId::allocate();
        submit(&mut failed, request, serde_json::json!({"choice":"failed"}));
        assert!(failed.save().is_err()); // Ordered fence after the actual asynchronous attempt.
        let results = failed.saved();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].request, Some(request));
        assert!(results[0].error.is_some());
        assert_eq!(fs::read(&original.path).unwrap(), before);
    }

    #[test]
    fn retained_delivery_survives_an_abandoned_generation_without_another_disk_write() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = writes.clone();
        let writer = DesktopStoreWriter::start_using(store.path.clone(), move |path, contents| {
            counted.fetch_add(1, Ordering::SeqCst);
            DesktopStore::write_contents(path, contents)
        });
        store.writer.set(writer).unwrap();
        let request = PersistentWriteId::allocate();
        submit(
            &mut store,
            request,
            serde_json::json!({"choice":"retained"}),
        );
        store.save().unwrap();
        let first_delivery = store.saved();
        assert_eq!(first_delivery.len(), 1);
        assert_eq!(first_delivery[0].request, Some(request));
        assert_eq!(first_delivery[0].error, None);
        assert_eq!(writes.load(Ordering::SeqCst), 2);
        let durable = fs::read(&store.path).unwrap();
        // An exchanged or privately restored response has no acknowledgment.
        // The new active consumer receives the same immutable producer result.
        drop(first_delivery);
        let next_delivery = store.saved();
        assert_eq!(next_delivery.len(), 1);
        assert_eq!(next_delivery[0].request, Some(request));
        assert_eq!(store.saved(), next_delivery);
        assert_eq!(writes.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read(&store.path).unwrap(), durable);
        store.acknowledge_saved(&next_delivery[0]).unwrap();
        assert!(store.saved().is_empty());
        assert_eq!(writes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn only_the_exact_completed_result_can_release_its_reserved_custody() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(directory.path());
        let request = PersistentWriteId::allocate();
        let state = store.contents.generation.clone();
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &state).unwrap();
        prepared.reserve(&store).unwrap();
        let pending = DesktopStoreResult {
            request: Some(request),
            state,
            error: None,
        };
        assert!(store.acknowledge_saved(&pending).is_err());
        prepared.adopted(&store, true);
        prepared
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                true,
            )
            .unwrap();
        store.save().unwrap();
        let result = store.saved().remove(0);
        for replacement in [
            DesktopStoreResult {
                request: Some(PersistentWriteId::allocate()),
                ..result.clone()
            },
            DesktopStoreResult {
                state: serde_json::json!("other"),
                ..result.clone()
            },
            DesktopStoreResult {
                error: Some("different result".into()),
                ..result.clone()
            },
        ] {
            assert!(store.acknowledge_saved(&replacement).is_err());
            assert_eq!(store.saved(), vec![result.clone()]);
        }
        store.acknowledge_saved(&result).unwrap();
        assert!(store.acknowledge_saved(&result).is_err());
        assert!(store.saved().is_empty());
        assert_eq!(store.writer().outbox.lock().unwrap().reserved_bytes, 0);
    }

    #[test]
    fn full_result_custody_refuses_before_adoption_but_untagged_writes_remain_usable() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(directory.path());
        let before = store.contents.clone();
        let mut pending = Vec::new();
        for _ in 0..MAX_TAGGED_RESULTS {
            let request = PersistentWriteId::allocate();
            let mut prepared =
                PreparedPreferenceWrite::prepare(&tagged(request), &before.generation).unwrap();
            prepared.reserve(&store).unwrap();
            pending.push((request, prepared));
        }
        let refused = PersistentWriteId::allocate();
        let mut prepared =
            PreparedPreferenceWrite::prepare(&tagged(refused), &before.generation).unwrap();
        assert!(prepared.reserve(&store).is_err());
        assert!(prepared
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(refused)),
                true
            )
            .is_err());
        assert_eq!(store.contents, before);
        assert!(!store.path.exists());
        assert!(store.saved().is_empty());
        let duplicate = pending[0].0;
        let mut duplicate =
            PreparedPreferenceWrite::prepare(&tagged(duplicate), &before.generation).unwrap();
        assert!(duplicate.reserve(&store).is_err());
        store.save().unwrap();
        assert_eq!(read_desktop_store(&store.path).into_contents(), before);
        let (request, mut admitted) = pending.remove(0);
        admitted.adopted(&store, true);
        admitted
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                true,
            )
            .unwrap();
        store.save().unwrap();
        let result = store.saved().remove(0);
        store.acknowledge_saved(&result).unwrap();
        let fresh = PersistentWriteId::allocate();
        let mut fresh =
            PreparedPreferenceWrite::prepare(&tagged(fresh), &before.generation).unwrap();
        fresh.reserve(&store).unwrap();
        assert_eq!(
            store.writer().outbox.lock().unwrap().slots.len(),
            MAX_TAGGED_RESULTS
        );
    }

    #[test]
    fn custody_accounts_named_snapshot_and_bounded_error_bytes_before_admission() {
        let directory = tempfile::tempdir().unwrap();
        let store = store(directory.path());
        let maximum = serde_json::Value::String("x".repeat(MAX_PERSISTENT_STATE_BYTES - 2));
        assert_eq!(
            serde_json::to_vec(&maximum).unwrap().len(),
            MAX_PERSISTENT_STATE_BYTES
        );
        let request = PersistentWriteId::allocate();
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &maximum).unwrap();
        prepared.reserve(&store).unwrap();
        assert_eq!(
            store.writer().outbox.lock().unwrap().reserved_bytes,
            MAX_TAGGED_RESULT_BYTES
        );
        let too_large = serde_json::Value::String("x".repeat(MAX_PERSISTENT_STATE_BYTES));
        let mut oversized =
            PreparedPreferenceWrite::prepare(&tagged(PersistentWriteId::allocate()), &too_large)
                .unwrap();
        assert!(oversized.reserve(&store).is_err());
        prepared.reject(&store, &"\n".repeat(MAX_TAGGED_ERROR_CHARS + 1));
        let result = store.saved().remove(0);
        assert_eq!(
            result.error.as_ref().unwrap().chars().count(),
            MAX_TAGGED_ERROR_CHARS
        );
        let encoded = serde_json::to_vec(&serde_json::json!({
            "request": result.request, "state": result.state, "error": result.error,
        }))
        .unwrap();
        assert!(encoded.len() <= MAX_TAGGED_RESULT_BYTES);
        assert_eq!(store.saved(), vec![result.clone()]);
        store.acknowledge_saved(&result).unwrap();
        assert_eq!(store.writer().outbox.lock().unwrap().reserved_bytes, 0);
        assert!(!store.path.exists());
    }

    #[test]
    fn duplicate_completion_is_idempotent_and_a_conflicting_result_never_replaces_it() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let request = PersistentWriteId::allocate();
        submit(
            &mut store,
            request,
            serde_json::json!({"choice":"complete"}),
        );
        store.save().unwrap();
        let result = store.saved().remove(0);
        store.writer().failures.send(result.clone()).unwrap();
        assert_eq!(store.saved(), vec![result.clone()]);
        let mut conflict = result.clone();
        conflict.error = Some("a different result".into());
        assert!(store
            .writer()
            .outbox
            .lock()
            .unwrap()
            .complete(conflict)
            .is_err());
        assert_eq!(store.saved(), vec![result.clone()]);
        store.acknowledge_saved(&result).unwrap();
        assert!(store.saved().is_empty());
    }

    #[test]
    fn a_new_broker_store_cannot_recover_an_old_tag_from_equal_durable_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let mut first = store(directory.path());
        let request = PersistentWriteId::allocate();
        submit(&mut first, request, serde_json::json!({"choice":"saved"}));
        first.save().unwrap();
        let unacknowledged = first.saved().remove(0);
        let loaded = read_desktop_store(&first.path);
        drop(first);
        let second = DesktopStore::from_load(directory.path().join("desktop.json"), loaded);
        assert_eq!(second.contents.generation, unacknowledged.state);
        assert!(second.saved().is_empty());
        assert!(second.acknowledge_saved(&unacknowledged).is_err());
    }

    fn full_outbox_with_delivery(
        store: &mut DesktopStore,
    ) -> (DesktopStoreResult, Vec<PreparedPreferenceWrite>) {
        let first = PersistentWriteId::allocate();
        submit(store, first, serde_json::json!({"choice":"old"}));
        store.save().unwrap();
        let delivered = store.saved().remove(0);
        let mut held = Vec::new();
        for _ in 1..MAX_TAGGED_RESULTS {
            let request = PersistentWriteId::allocate();
            let mut prepared =
                PreparedPreferenceWrite::prepare(&tagged(request), &store.contents.generation)
                    .unwrap();
            prepared.reserve(store).unwrap();
            held.push(prepared);
        }
        (delivered, held)
    }

    #[test]
    fn full_outbox_commits_one_conditional_replacement_before_the_actual_new_write() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let (old, _held) = full_outbox_with_delivery(&mut store);
        let next = PersistentWriteId::allocate();
        let requested = serde_json::json!({"choice":"next"});
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(next), &requested).unwrap();
        prepared.reserve_for_delivery(&store, Some(&old)).unwrap();
        assert_eq!(store.saved(), vec![old.clone()]);
        assert!(
            store.acknowledge_saved(&old).is_err(),
            "conditional credit cannot acknowledge early"
        );
        assert_eq!(
            read_desktop_store(&store.path).into_contents().generation,
            old.state
        );
        {
            let outbox = store.writer().outbox.lock().unwrap();
            assert_eq!(outbox.slots.len(), MAX_TAGGED_RESULTS);
            assert!(
                outbox.replacement.as_ref().unwrap().next.reserved_bytes <= MAX_TAGGED_RESULT_BYTES
            );
        }
        prepared.adopted(&store, true); // The actual state installer commits at this boundary.
        assert!(store.saved().is_empty());
        assert!(store.writer().outbox.lock().unwrap().replacement.is_none());
        store.contents.generation = requested.clone();
        prepared
            .save(&store, PreferenceWriteTrigger::Changed, true)
            .unwrap();
        prepared
            .save(&store, PreferenceWriteTrigger::Explicit(Some(next)), true)
            .unwrap();
        store.save().unwrap();
        let results = store.saved();
        assert_eq!(
            results,
            vec![DesktopStoreResult {
                request: Some(next),
                state: requested,
                error: None,
            }]
        );
        assert_eq!(
            store.writer().outbox.lock().unwrap().slots.len(),
            MAX_TAGGED_RESULTS
        );
        store.acknowledge_saved(&results[0]).unwrap();
    }

    #[test]
    fn non_adoption_abandons_only_the_tentative_replacement_and_preserves_redelivery() {
        for explicit_refusal in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let mut store = store(directory.path());
            let (old, _held) = full_outbox_with_delivery(&mut store);
            let before = fs::read(&store.path).unwrap();
            let next = PersistentWriteId::allocate();
            let requested = serde_json::json!({"choice":"unadopted"});
            {
                let mut prepared =
                    PreparedPreferenceWrite::prepare(&tagged(next), &requested).unwrap();
                prepared.reserve_for_delivery(&store, Some(&old)).unwrap();
                if explicit_refusal {
                    prepared.reject(&store, "lock or held-frame adoption refused");
                }
                // Abandoning a failed exchange/preparation has the same custody
                // rule; the old completed result belongs to the broker, not it.
            }
            assert_eq!(store.saved(), vec![old.clone()]);
            assert_eq!(fs::read(&store.path).unwrap(), before);
            assert!(store.writer().outbox.lock().unwrap().replacement.is_none());
            let mut replacement_generation = PreparedPreferenceWrite::untagged();
            replacement_generation
                .reserve_for_delivery(&store, Some(&old))
                .unwrap();
            replacement_generation.adopted(&store, true);
            assert!(store.saved().is_empty());
            assert_eq!(fs::read(&store.path).unwrap(), before);
        }
    }

    #[test]
    fn full_custody_replacement_keeps_exact_failure_when_the_actual_writer_has_stopped() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let (old, _held) = full_outbox_with_delivery(&mut store);
        let before = fs::read(&store.path).unwrap();
        let writer = store.writer.get_mut().unwrap();
        writer.sender.take();
        writer.thread.take().unwrap().join().unwrap();
        let request = PersistentWriteId::allocate();
        let requested = serde_json::json!({"choice":"not_written"});
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &requested).unwrap();
        prepared.reserve_for_delivery(&store, Some(&old)).unwrap();
        assert_eq!(store.saved(), vec![old]);
        prepared.adopted(&store, true);
        store.contents.generation = requested.clone();
        assert!(prepared
            .save(&store, PreferenceWriteTrigger::Changed, true)
            .is_err());
        prepared
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                true,
            )
            .unwrap();
        let results = store.saved();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].request, Some(request));
        assert_eq!(results[0].state, requested);
        assert!(results[0].error.is_some());
        assert_eq!(store.saved(), results);
        assert_eq!(fs::read(&store.path).unwrap(), before);
        assert_eq!(
            store.writer().outbox.lock().unwrap().slots.len(),
            MAX_TAGGED_RESULTS
        );
        store.acknowledge_saved(&results[0]).unwrap();
        assert!(store.saved().is_empty());
    }

    #[test]
    fn adopted_replacement_suppression_is_retained_only_after_the_credit_commits() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let (old, _held) = full_outbox_with_delivery(&mut store);
        let before = fs::read(&store.path).unwrap();
        let request = PersistentWriteId::allocate();
        let requested = serde_json::json!({"choice":"suppressed"});
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(request), &requested).unwrap();
        prepared.reserve_for_delivery(&store, Some(&old)).unwrap();
        assert_eq!(store.saved(), vec![old]);
        prepared.adopted(&store, false);
        prepared
            .save(
                &store,
                PreferenceWriteTrigger::Explicit(Some(request)),
                true,
            )
            .unwrap();
        let results = store.saved();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].request, Some(request));
        assert_eq!(results[0].state, requested);
        assert!(results[0].error.is_some());
        assert_eq!(fs::read(&store.path).unwrap(), before);
        assert!(store.writer().outbox.lock().unwrap().replacement.is_none());
        assert_eq!(store.saved(), results);
        store.acknowledge_saved(&results[0]).unwrap();
    }

    #[test]
    fn conditional_credit_refuses_a_second_preparation_or_a_foreign_result() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = store(directory.path());
        let (old, _held) = full_outbox_with_delivery(&mut store);
        let first = PersistentWriteId::allocate();
        let mut prepared = PreparedPreferenceWrite::prepare(&tagged(first), &old.state).unwrap();
        prepared.reserve_for_delivery(&store, Some(&old)).unwrap();
        let second = PersistentWriteId::allocate();
        let mut other = PreparedPreferenceWrite::prepare(&tagged(second), &old.state).unwrap();
        assert!(other.reserve_for_delivery(&store, Some(&old)).is_err());
        let foreign = DesktopStoreResult {
            request: Some(PersistentWriteId::allocate()),
            ..old.clone()
        };
        assert!(other.reserve_for_delivery(&store, Some(&foreign)).is_err());
        assert_eq!(store.saved(), vec![old.clone()]);
        drop(prepared);
        other.reserve_for_delivery(&store, Some(&old)).unwrap();
        assert_eq!(
            store
                .writer()
                .outbox
                .lock()
                .unwrap()
                .replacement
                .as_ref()
                .unwrap()
                .next
                .request,
            second
        );
        drop(other);
        assert_eq!(store.saved(), vec![old]);
    }
}

#[cfg(test)]
mod snapshot_copy_tests {
    use super::*;

    #[test]
    fn a_snapshot_runs_while_a_fork_taken_during_its_copy_holds_everything() {
        // Broker threads fork while copying executables; if the broker held the write fd open, a
        // fork would keep it from running ("Text file busy") until exec, so a child performs the
        // copy.
        let root = tempfile::tempdir().unwrap();
        let catalog_directory = root.path().join("bundles");
        let desktop_bytes = b"#!/bin/sh\nprintf 'snapshot ran\\n'\n";
        let renderer_bytes = b"#!/bin/sh\nprintf 'renderer ran\\n'\n";
        let candidate_id = generation_content_id(BTreeMap::from([
            (
                DESKTOP_BUNDLE_ENTRY.to_owned(),
                (
                    u64::try_from(desktop_bytes.len()).unwrap(),
                    Sha256::digest(desktop_bytes).into(),
                ),
            ),
            (
                RENDERER_BUNDLE_ENTRY.to_owned(),
                (
                    u64::try_from(renderer_bytes.len()).unwrap(),
                    Sha256::digest(renderer_bytes).into(),
                ),
            ),
        ]))
        .unwrap();
        let bundle = catalog_directory.join(&candidate_id);
        fs::create_dir_all(bundle.join("applications")).unwrap();
        seeddesk_atomic_file::write(bundle.join("seeddesk-desktop"), desktop_bytes).unwrap();
        fs::set_permissions(
            bundle.join("seeddesk-desktop"),
            fs::Permissions::from_mode(0o500),
        )
        .unwrap();
        seeddesk_atomic_file::write(bundle.join("seeddesk-renderer"), renderer_bytes).unwrap();
        fs::set_permissions(
            bundle.join("seeddesk-renderer"),
            fs::Permissions::from_mode(0o500),
        )
        .unwrap();
        let snapshots = root.path().join("snapshots");
        fs::create_dir(&snapshots).unwrap();
        let catalog = GenerationCatalog {
            directory: OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY)
                .open(&catalog_directory)
                .unwrap(),
            canonical_ref: root.path().join("canonical"),
            control_socket: root.path().join("control.sock"),
            snapshot_directory: snapshots,
        };

        let holder = fork_when_a_copy_is_written();
        let mut copied = COPIED_FILE_WRITTEN.take().unwrap();
        let lease_path =
            catalog_directory.join(seeddesk_core::generation_bundle::lifetime::LOCK_NAME);
        let copying_lease_path = lease_path.clone();
        COPIED_FILE_WRITTEN.set(Some(Box::new(move |path| {
            let file = File::open(&copying_lease_path).unwrap();
            assert!(seeddesk_core::lock_diagnostics::HeldFlock::acquire(
                file, seeddesk_core::lock_diagnostics::LockMode::Exclusive, true,
                seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::GenerationBundleCleanup,
            ).unwrap().is_err(), "collection acquired a source while its snapshot was copying");
            copied(path)
        })));
        let snapshot = catalog.snapshot(&GenerationTarget::Candidate(candidate_id.clone()));
        COPIED_FILE_WRITTEN.set(None);
        let snapshot = snapshot.unwrap();
        let holder = holder.take();
        assert!(holder.is_some(), "the snapshot was never written by a copy");
        assert_eq!(snapshot.candidate_id, candidate_id);
        // The separate snapshot now owns its bytes. Even the fork taken during
        // copying must not keep the source lease after HeldFlock drops.
        let _retirement = seeddesk_core::lock_diagnostics::HeldFlock::acquire(
            File::open(lease_path).unwrap(),
            seeddesk_core::lock_diagnostics::LockMode::Exclusive,
            true,
            seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::GenerationBundleCleanup,
        )
        .unwrap()
        .expect("the completed snapshot still retained its source lease");
        assert_eq!(
            fs::metadata(&snapshot.desktop)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o555
        );
        assert_eq!(
            fs::metadata(&snapshot.renderer_executable)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o555
        );
        assert_eq!(
            fs::read(&snapshot.renderer_executable).unwrap(),
            renderer_bytes
        );

        let output = Command::new(&snapshot.desktop)
            .output()
            .expect("a fork taken during the copy holds nothing that keeps it from running");
        drop(holder);
        assert_eq!(output.stdout, b"snapshot ran\n");
    }
}

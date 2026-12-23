//! Long-lived system-service connection. No policy, timers for user idleness,
//! or application lifetime is transferred into this service thread.
use super::charge_threshold::{self, Admission as ChargeAdmission};
use super::power_results::PowerResults;
use super::service_user_bus::{BusIdentity, UserBus};
use super::session_brightness::{set_brightness, valid_login_object, BACKLIGHT};
use crate::{
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        PROPERTIES_INTERFACE,
    },
    desktop_protocol::*,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex, MutexGuard, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

/// Process-wide flag so broker waits yield to sleep protection; in tests only harnessed sessions
/// raise it.
pub(super) static SESSION_PROTECTION: SessionProtection = SessionProtection {
    pending: AtomicBool::new(false),
    raised: seeddesk_wait::Signal::new(),
};

/// Whether a sleep preparation is not yet secured, and the wake every waiter
/// that yields to it watches beside what it waits for.
pub(super) struct SessionProtection {
    pending: AtomicBool,
    raised: seeddesk_wait::Signal,
}

impl SessionProtection {
    pub(super) fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    fn raise(&self) {
        self.pending.store(true, Ordering::Release);
        self.raised.notify();
    }

    /// The loop has protected the session.
    pub(super) fn settle(&self) {
        self.pending.store(false, Ordering::Release);
    }

    /// A wake that becomes readable whenever protection is raised, kept for
    /// this thread's life: a waiter that saw it clears it and asks
    /// [`SessionProtection::is_pending`].
    pub(super) fn wake(&self) -> std::io::Result<Arc<seeddesk_wait::Wake>> {
        thread_local! {
            static WAKE: std::cell::OnceCell<Arc<seeddesk_wait::Wake>> =
                const { std::cell::OnceCell::new() };
        }
        WAKE.with(|wake| {
            if let Some(wake) = wake.get() {
                return Ok(Arc::clone(wake));
            }
            let subscribed = self.raised.subscribe()?;
            let _ = wake.set(Arc::clone(&subscribed));
            Ok(subscribed)
        })
    }
}

const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
/// The display manager that offers a greeter for switching users: LightDM's
/// seat interface, the one SeedDesk supports.
const DISPLAY_MANAGER: &str = "org.freedesktop.DisplayManager";
const DISPLAY_MANAGER_SEAT: &str = "org.freedesktop.DisplayManager.Seat";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const BATTERY: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const POLL: Duration = Duration::from_secs(5);
// Service startup can exceed three seconds on a loaded build host. Missing
// services answer immediately; this bound covers an unresponsive authority.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const POWER_SERVICE_CALL: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.power_service_call");
/// A held sleep delay waits for the event loop to protect the session before
/// it is released on a lost connection.
const POWER_SLEEP_DELAY_RELEASE: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.power_sleep_delay_release");
const POWER_SLEEP_DELAY_RELEASE_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_RETRY: Duration = Duration::from_secs(5);
/// How soon logind is asked again about a sleep mode it answered with an error or not at all.
const CAPABILITY_RETRY: Duration = Duration::from_secs(60);
/// A query answered later than this is named in the journal.
const SLOW_QUERY: Duration = Duration::from_secs(2);

const SLEEP_MODES: [SleepMode; 3] = [
    SleepMode::Suspend,
    SleepMode::Hibernate,
    SleepMode::SuspendThenHibernate,
];

fn sleep_methods(mode: SleepMode) -> (&'static str, &'static str) {
    match mode {
        SleepMode::Suspend => ("CanSuspend", "SuspendWithFlags"),
        SleepMode::Hibernate => ("CanHibernate", "HibernateWithFlags"),
        SleepMode::SuspendThenHibernate => {
            ("CanSuspendThenHibernate", "SuspendThenHibernateWithFlags")
        }
    }
}

#[derive(Default)]
struct SleepCapabilities(BTreeSet<SleepMode>);

impl SleepCapabilities {
    fn set(&mut self, mode: SleepMode, available: bool) {
        if available {
            self.0.insert(mode);
        } else {
            self.0.remove(&mode);
        }
    }

    fn publish(&self, flags: &Self, state: &mut PowerState) {
        let available = |mode| self.0.contains(&mode) && flags.0.contains(&mode);
        state.suspend_available = available(SleepMode::Suspend);
        state.hibernate_available = available(SleepMode::Hibernate);
        state.suspend_then_hibernate_available = available(SleepMode::SuspendThenHibernate);
    }
}

/// When logind is asked which sleep modes the host offers.
///
/// Each question has logind ask polkit, which keeps memory for every one, so none is asked on a
/// timer: only on a new connection, after a resume, when the desktop shows its sleep actions,
/// directly before sleeping, and when something that withheld a mode is gone.
struct SleepQuestions {
    /// Every mode is to be asked about.
    due: bool,
    /// The desktop's requests already answered by a round ([`Desired::sleep_questions`]).
    asked: u64,
    /// Something a withheld answer can rest on changed: a sleep blocker or another login went, or
    /// this login became the active one.
    recheck: bool,
    active: bool,
    blocked: bool,
    /// Modes logind refused for now, rather than as unsupported.
    withheld: BTreeSet<SleepMode>,
    /// Modes whose question failed or is still unanswered, asked again at `retry`.
    unanswered: BTreeSet<SleepMode>,
    retry: Instant,
    /// The admitted sleep action waiting for its mode's fresh answer, and then for its turn.
    waiting: Option<PowerOperation>,
    answered: Option<PowerOperation>,
}

impl SleepQuestions {
    fn new(asked: u64) -> Self {
        Self {
            due: true,
            asked,
            recheck: false,
            active: false,
            blocked: false,
            withheld: BTreeSet::new(),
            unanswered: BTreeSet::new(),
            retry: crate::clock::behaviour(),
            waiting: None,
            answered: None,
        }
    }

    /// Takes logind's answer about `mode`, a late one included, and returns whether it offers it.
    fn answer(&mut self, mode: SleepMode, answer: Option<&str>) -> bool {
        self.unanswered.remove(&mode);
        if matches!(answer, Some("yes" | "na")) {
            self.withheld.remove(&mode);
        } else {
            self.withheld.insert(mode);
        }
        self.settle(mode);
        answer == Some("yes")
    }

    fn failed(&mut self, mode: SleepMode) {
        self.unanswered.insert(mode);
        self.retry = crate::clock::behaviour() + CAPABILITY_RETRY;
        self.settle(mode);
    }

    fn settle(&mut self, mode: SleepMode) {
        if let Some(operation) = self
            .waiting
            .take_if(|operation| operation.sleep_mode() == Some(mode))
        {
            self.answered = Some(operation);
        }
    }

    /// The machine sleeps, or slept, for another reason. An action still waiting for its answer is
    /// given up: carried out later, it would put the machine back to sleep once somebody woke it.
    fn slept(&mut self) -> Option<PowerOperation> {
        self.waiting.take().or_else(|| self.answered.take())
    }

    fn follow_active(&mut self, active: bool) {
        self.recheck |= active && !self.active;
        self.active = active;
    }

    fn follow_blockers(&mut self, blocked: bool) {
        self.recheck |= self.blocked && !blocked;
        self.blocked = blocked;
    }

    /// Whether a round is to be asked now; `outstanding` says a question still awaits its answer,
    /// which decides whether anything was withheld.
    fn take_due(&mut self, outstanding: bool) -> bool {
        if self.recheck && !outstanding {
            self.recheck = false;
            self.due |= !self.withheld.is_empty();
        }
        self.due |= !self.unanswered.is_empty() && crate::clock::behaviour() >= self.retry;
        std::mem::take(&mut self.due)
    }
}

/// Every sleep mode uses the same live resources; only its host capability
/// differs. A pending action retains these resources until the broker has
/// protected the session on PrepareForSleep.
fn sleep_refusal(
    state: &PowerState,
    mode: SleepMode,
    inhibitors_known: bool,
    inhibited: bool,
    action_pending: bool,
) -> Option<PowerOutcome> {
    if state.preparing || action_pending {
        Some(PowerOutcome::Busy)
    } else if !state.session_active
        || !state.can_sleep(mode)
        || !state.sleep_delay
        || !inhibitors_known
    {
        Some(PowerOutcome::Unavailable)
    } else if state.sleep_inhibited || inhibited {
        Some(PowerOutcome::Inhibited)
    } else {
        None
    }
}

#[derive(Default)]
pub(super) struct Desired {
    active: AtomicBool,
    /// A queued charging request cannot survive a switch away and back.
    charge_epoch: AtomicU64,
    claim_lid: AtomicBool,
    sleep_inhibited: AtomicBool,
    idle_inhibited: AtomicBool,
    prepared: AtomicU64,
    /// The login this desktop runs inside, once the broker took it up: the
    /// monitor follows the machine's requests to lock and unlock it and keeps
    /// its locked hint current.
    login: OnceLock<String>,
    /// Whether the lock screen stands, which the login's locked hint says.
    locked: AtomicBool,
    /// The seat of the display manager that opened this login and can show
    /// its greeter, when one did.
    greeter_seat: OnceLock<String>,
    /// How many times the desktop asked for the greeter. The monitor asks the
    /// display manager once for each.
    greeter_requests: AtomicU64,
    /// How many times the desktop began showing its sleep actions. The monitor asks logind which
    /// modes it offers once for each.
    sleep_questions: AtomicU64,
    stopped: AtomicBool,
    /// Wakes the service thread for a command, its stop, any desired-state
    /// change, or the session's protection of a sleep preparation.
    changed: seeddesk_wait::Signal,
    /// Whether the headless session harness started this monitor, in a test
    /// build: only such a monitor raises [`SESSION_PROTECTION`].
    #[cfg(test)]
    harnessed: bool,
    /// Requested at an iteration's start and answered after that iteration
    /// consumed the broker's desired state and published its observation.
    #[cfg(test)]
    checkpoint: Mutex<Option<SyncSender<()>>>,
    /// The queries awaiting an answer as the thread last went to wait, so that a test moves the
    /// clock past a deadline only while nothing but what it holds back is outstanding.
    #[cfg(test)]
    outstanding: seeddesk_wait::Shared<Vec<&'static str>>,
}

impl Desired {
    fn charge_admission(&self, preparing: bool) -> ChargeAdmission {
        ChargeAdmission {
            active: self.active.load(Ordering::Acquire) && !preparing,
            epoch: self.charge_epoch.load(Ordering::Acquire),
        }
    }

    pub fn set_active(&self, active: bool) {
        if self.active.swap(active, Ordering::AcqRel) != active {
            self.charge_epoch.fetch_add(1, Ordering::AcqRel);
            self.changed.notify();
        }
    }

    pub fn set_claim_lid(&self, enabled: bool) {
        if self.claim_lid.swap(enabled, Ordering::AcqRel) != enabled {
            self.changed.notify();
        }
    }

    pub fn set_sleep_inhibited(&self, inhibited: bool) {
        if self.sleep_inhibited.swap(inhibited, Ordering::AcqRel) != inhibited {
            self.changed.notify();
        }
    }

    pub fn set_idle_inhibited(&self, inhibited: bool) {
        if self.idle_inhibited.swap(inhibited, Ordering::AcqRel) != inhibited {
            self.changed.notify();
        }
    }

    pub fn set_locked(&self, locked: bool) -> bool {
        let previous = self.locked.swap(locked, Ordering::AcqRel);
        if previous != locked {
            self.changed.notify();
        }
        previous
    }
    /// In production every monitor raises process-wide SESSION_PROTECTION; in test builds only the
    /// headless session harness does so unit tests sharing the global flag do not interfere.
    #[cfg(not(test))]
    fn raises_session_protection(&self) -> bool {
        true
    }

    #[cfg(test)]
    fn raises_session_protection(&self) -> bool {
        self.harnessed
    }

    /// The desktop shows its sleep actions: what logind offers is asked afresh.
    pub fn ask_sleep_modes(&self) {
        self.sleep_questions.fetch_add(1, Ordering::AcqRel);
        self.changed.notify();
    }

    /// The broker has protected the session for the sleep preparation of
    /// `epoch`, which releases its delay.
    pub fn prepare(&self, epoch: u64) {
        self.prepared.store(epoch, Ordering::Release);
        self.changed.notify();
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.changed.notify();
    }

    /// Asks every generation exchange and capture finalization the broker is
    /// waiting in to yield to session protection.
    ///
    /// `_published` is the held observation that already states why. The broker reads it under
    /// the same lock, so it can neither yield before the reason is there, which would have it
    /// restore an interrupted desktop nothing has locked yet and give up on it, nor protect the
    /// session and settle the request before it is made, which would leave it standing for good.
    fn raise_session_protection(&self, _published: &MutexGuard<'_, PowerState>) {
        if self.raises_session_protection() {
            SESSION_PROTECTION.raise();
        }
    }
}

/// Synchronizes a headless observation with one complete service iteration,
/// including descriptor release, without advancing the broker's loop.
#[cfg(test)]
pub(super) struct ServiceCheckpoint(Arc<Desired>);

#[cfg(test)]
impl ServiceCheckpoint {
    pub(super) fn wait(&self) {
        const HANG_GUARD: Duration = Duration::from_secs(120);
        let (sent, done) = mpsc::sync_channel(1);
        let previous = self.0.checkpoint.lock().unwrap().replace(sent);
        assert!(
            previous.is_none(),
            "a power service checkpoint was already outstanding"
        );
        self.0.changed.notify();
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            match done.recv_timeout(Duration::from_millis(10)) {
                Ok(()) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("the power service stopped before completing its checkpoint");
                }
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the power service never completed its checkpoint"
            );
        }
    }
}

#[derive(Default)]
struct PowerConnection {
    epoch: u64,
    resume: u64,
    delay: Option<HeldInhibitor>,
    /// Since when the sleep delay this connection once held has been missing.
    delay_missing: Option<Instant>,
    /// Acquisition can fail independently of observations and held descriptors.
    user_bus: InhibitorClient,
    /// How many greeter requests have been passed to the display manager, so
    /// a reconnection never asks again for one already asked.
    greeter_sent: u64,
    /// Admitted sleep actions awaiting logind's answer. A reconnect must
    /// complete them rather than lose them.
    sleep_requests: BTreeSet<u64>,
    /// Admitted backlight requests awaiting logind's answer, or the login's
    /// object they are asked of; completed like sleep actions on a reconnect.
    brightness_requests: BTreeSet<u64>,
    charge: Option<charge_threshold::Client>,
}

impl PowerConnection {
    /// The services stopped answering or went away. Returns the epoch the broker has to protect
    /// the session for before the held sleep delay may go, or none while no delay is held.
    ///
    /// `published` is the last observation handed to the broker: unless it, or an announcement it
    /// does not carry yet, says the machine was going to sleep, the epoch is a disturbance's.
    fn disturbed(&mut self, published: &PowerState) -> Option<(u64, bool)> {
        self.delay.as_ref()?;
        let sleeping = published.preparing || published.sleep_epoch != self.epoch;
        self.epoch = self.epoch.saturating_add(1);
        Some((self.epoch, !sleeping))
    }

    fn interrupt_sleep(
        &mut self,
        results: &PowerResults,
        shared: &Mutex<PowerState>,
        published: &seeddesk_wait::Signal,
    ) {
        if let Some(mut charge) = self.charge.take() {
            charge.disconnected();
            let mut state = shared.lock().unwrap();
            state.charge_thresholds.clear();
            for result in charge.take_results() {
                state.last_result = Some(result);
                results.complete(result);
            }
            drop(state);
            published.notify();
        }
        if self.sleep_requests.is_empty() && self.brightness_requests.is_empty() {
            return;
        }
        let mut state = shared.lock().unwrap();
        let brightness = std::mem::take(&mut self.brightness_requests);
        for request in std::mem::take(&mut self.sleep_requests)
            .into_iter()
            .chain(brightness)
        {
            let result = PowerResult {
                request,
                outcome: PowerOutcome::Failed,
            };
            state.last_result = Some(result);
            results.complete(result);
        }
        drop(state);
        published.notify();
    }
}

/// Summary of authenticated `Lock` and `Unlock` signals received for this
/// desktop's login since the broker last drained them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoginRequestBatch {
    Empty,
    Lock,
    Unlock,
    LockThenUnlock,
}

impl LoginRequestBatch {
    pub(super) fn lock_seen(self) -> bool {
        matches!(self, Self::Lock | Self::LockThenUnlock)
    }

    pub(super) fn trailing_unlock(self) -> bool {
        matches!(self, Self::Unlock | Self::LockThenUnlock)
    }
}

/// Coalesces logind Lock/Unlock signals for this login (from display manager, loginctl, or lid
/// policy): Lock supersedes an earlier unconsumed Unlock in the batch, while Unlock preserves a
/// preceding Lock.
#[derive(Default)]
pub(super) struct LoginRequests {
    pending: AtomicU8,
}

impl LoginRequests {
    const LOCK_SEEN: u8 = 1;
    const TRAILING_UNLOCK: u8 = 2;

    pub(super) fn record_lock(&self) {
        self.pending.store(Self::LOCK_SEEN, Ordering::Release);
    }

    pub(super) fn record_unlock(&self) {
        self.pending
            .fetch_or(Self::TRAILING_UNLOCK, Ordering::AcqRel);
    }

    pub(super) fn take(&self) -> LoginRequestBatch {
        Self::decode(self.pending.swap(0, Ordering::AcqRel))
    }

    #[cfg(test)]
    pub(super) fn peek(&self) -> LoginRequestBatch {
        Self::decode(self.pending.load(Ordering::Acquire))
    }

    fn decode(bits: u8) -> LoginRequestBatch {
        match bits {
            0 => LoginRequestBatch::Empty,
            Self::LOCK_SEEN => LoginRequestBatch::Lock,
            Self::TRAILING_UNLOCK => LoginRequestBatch::Unlock,
            _ => LoginRequestBatch::LockThenUnlock,
        }
    }
}

pub(super) struct PowerMonitor {
    pub desired: Arc<Desired>,
    pub login_requests: Arc<LoginRequests>,
    observation: Arc<Mutex<PowerState>>,
    /// Raised every time the service thread publishes what it observed or a
    /// login request arrived; the broker's loop wakes on it
    /// ([`Self::publications`]). The thread holds its own share.
    published: Arc<seeddesk_wait::Signal>,
    commands: SyncSender<QueuedOperation>,
    results: Arc<PowerResults>,
    /// The last sleep epoch raised because the services stopped answering, not because the
    /// machine was going to sleep.
    disturbance: Arc<AtomicU64>,
}

struct QueuedOperation {
    operation: PowerOperation,
    charge_epoch: u64,
}

impl PowerMonitor {
    pub fn start() -> Self {
        Self::start_with(
            Desired::default(),
            bus_path(),
            backlight_root(),
            BusIdentity::DesktopLogin,
        )
    }

    #[cfg(test)]
    fn start_at(bus_path: PathBuf, backlight_root: PathBuf) -> Self {
        Self::start_with(
            Desired::default(),
            bus_path,
            backlight_root,
            BusIdentity::Test,
        )
    }

    /// Harnessed monitor for tests using logind/UPower stand-ins at `bus_path` and a backlight tree
    /// at `backlight_root` inside the test seal; raises SESSION_PROTECTION like a production
    /// monitor.
    #[cfg(test)]
    pub fn harnessed(bus_path: PathBuf, backlight_root: PathBuf) -> Self {
        Self::start_with(
            Desired {
                harnessed: true,
                ..Desired::default()
            },
            bus_path,
            backlight_root,
            BusIdentity::Test,
        )
    }

    fn start_with(
        desired: Desired,
        bus_path: PathBuf,
        backlight_root: PathBuf,
        identity: BusIdentity,
    ) -> Self {
        let desired = Arc::new(desired);
        let login_requests = Arc::new(LoginRequests::default());
        let observation = Arc::new(Mutex::new(PowerState::default()));
        let published = Arc::new(seeddesk_wait::Signal::new());
        let results = Arc::new(PowerResults::default());
        let (commands, receiver) = mpsc::sync_channel(8);
        let shared = Arc::clone(&observation);
        let publishing = Arc::clone(&published);
        let wanted = Arc::clone(&desired);
        let requests = Arc::clone(&login_requests);
        let completing = Arc::clone(&results);
        let disturbance = Arc::new(AtomicU64::new(0));
        let disturbed = Arc::clone(&disturbance);
        if let Err(error) = thread::Builder::new()
            .name("power-services".into())
            .spawn(move || {
                let mut connection = PowerConnection::default();
                // Subscribed for the thread's life, before anything it waits
                // for can happen.
                let woken = match wanted.changed.subscribe() {
                    Ok(woken) => woken,
                    Err(error) => {
                        tracing::warn!(event = "power_service_unavailable", error = %error);
                        return;
                    }
                };
                while !wanted.stopped.load(Ordering::Acquire) {
                    let mut reconnect = RECONNECT_RETRY;
                    if let Err(error) = run(
                        (&wanted, &woken),
                        &requests,
                        (&shared, &publishing),
                        &completing,
                        &receiver,
                        &mut connection,
                        (&bus_path, &backlight_root, identity),
                    ) {
                        tracing::warn!(event = "power_service_unavailable", error = %error);
                        // Preserve a held sleep delay across service errors until the broker
                        // protects the session.
                        let backlights = read_backlights(&backlight_root);
                        let mut observation = shared.lock().unwrap();
                        let protecting = connection.disturbed(&observation);
                        *observation = PowerState {
                            sleep_epoch: connection.epoch,
                            resume_serial: connection.resume,
                            backlights,
                            ..PowerState::default()
                        };
                        if let Some((epoch, disturbance)) = protecting {
                            if disturbance {
                                disturbed.store(epoch, Ordering::Release);
                            }
                            wanted.raise_session_protection(&observation);
                        }
                        drop(observation);
                        connection.interrupt_sleep(&completing, &shared, &publishing);
                        publishing.notify();
                        let release =
                            POWER_SLEEP_DELAY_RELEASE.within(POWER_SLEEP_DELAY_RELEASE_TIMEOUT);
                        while connection.delay.is_some()
                            && wanted.prepared.load(Ordering::Acquire) != connection.epoch
                            && !wanted.stopped.load(Ordering::Acquire)
                        {
                            match seeddesk_wait::ready(
                                &*woken,
                                seeddesk_wait::Interest::Readable,
                                &release,
                            ) {
                                Ok(true) => {
                                    let _ = woken.clear();
                                }
                                Ok(false) | Err(_) => break,
                            }
                        }
                        if connection.delay.take().is_some() {
                            connection.delay_missing = Some(crate::clock::behaviour());
                            tracing::warn!(
                                event = "power_sleep_delay_lost",
                                "the machine can sleep before SeedDesk locks until a new delay is held"
                            );
                            // Nothing holds sleep back now, so the first attempt waits for nothing.
                            reconnect = Duration::ZERO;
                        }
                        connection.user_bus = InhibitorClient::default();
                    }
                    connection.interrupt_sleep(&completing, &shared, &publishing);
                    // Commands are still answered while the services are away,
                    // and a stop ends the thread at once; reconnecting waits
                    // for its retry on behaviour time.
                    let retry =
                        crate::clock::behaviour_until(crate::clock::behaviour() + reconnect);
                    loop {
                        if wanted.stopped.load(Ordering::Acquire) {
                            return;
                        }
                        // logind sets brightness and sleeps the machine:
                        // nothing can be done while it is out of reach.
                        while let Ok(QueuedOperation { operation, .. }) = receiver.try_recv() {
                            let backlights = read_backlights(&backlight_root);
                            let mut state = shared.lock().unwrap();
                            record_result(
                                &mut state,
                                &completing,
                                &publishing,
                                &operation,
                                PowerOutcome::Unavailable,
                            );
                            state.backlights = backlights;
                            drop(state);
                            publishing.notify();
                        }
                        match seeddesk_wait::ready(
                            &*woken,
                            seeddesk_wait::Interest::Readable,
                            &retry,
                        ) {
                            Ok(true) => {
                                let _ = woken.clear();
                            }
                            Ok(false) | Err(_) => break,
                        }
                    }
                }
            })
        {
            tracing::warn!(event = "power_service_unavailable", error = %error);
        }
        Self {
            desired,
            login_requests,
            observation,
            published,
            commands,
            results,
            disturbance,
        }
    }

    /// Whether sleep epoch `epoch` was raised because the machine's services stopped answering,
    /// rather than because the machine was going to sleep.
    pub(super) fn disturbed(&self, epoch: u64) -> bool {
        epoch != 0 && self.disturbance.load(Ordering::Acquire) == epoch
    }

    /// Follows the login this desktop runs inside, and the display manager's
    /// seat that can show its greeter, when one opened it. Set once.
    pub(super) fn follow_login(&self, login: &str, greeter_seat: Option<&str>) {
        let mut changed = self.desired.login.set(login.to_owned()).is_ok();
        if let Some(seat) = greeter_seat {
            changed |= self.desired.greeter_seat.set(seat.to_owned()).is_ok();
        }
        if changed {
            self.desired.changed.notify();
        }
    }

    pub(super) fn greeter_available(&self) -> bool {
        self.desired.greeter_seat.get().is_some()
    }

    pub(super) fn request_greeter(&self) {
        self.desired.greeter_requests.fetch_add(1, Ordering::AcqRel);
        self.desired.changed.notify();
    }

    /// A monitor with no service behind it, for the headless session harness:
    /// it never reaches logind or a backlight, so its state stays the default
    /// and every operation handed to it goes unanswered.
    #[cfg(test)]
    pub fn inert() -> Self {
        let (commands, _unanswered) = mpsc::sync_channel(8);
        Self {
            desired: Arc::new(Desired::default()),
            login_requests: Arc::new(LoginRequests::default()),
            observation: Arc::new(Mutex::new(PowerState::default())),
            published: Arc::new(seeddesk_wait::Signal::new()),
            commands,
            results: Arc::new(PowerResults::default()),
            disturbance: Arc::new(AtomicU64::new(0)),
        }
    }

    #[cfg(test)]
    pub(super) fn checkpoint(&self) -> ServiceCheckpoint {
        assert!(
            self.desired.harnessed,
            "only a headless session owns service checkpoints"
        );
        ServiceCheckpoint(Arc::clone(&self.desired))
    }

    /// Waits until `settled` holds of the names, in order, of the queries awaiting an answer.
    #[cfg(test)]
    pub(super) fn wait_until_outstanding(
        &self,
        what: &str,
        guard: &impl seeddesk_wait::Bound,
        mut settled: impl FnMut(&[&'static str]) -> bool,
    ) {
        let reached = self
            .desired
            .outstanding
            .wait_until(guard, |outstanding| {
                let mut outstanding = outstanding.clone();
                outstanding.sort_unstable();
                settled(&outstanding)
            })
            .is_some();
        assert!(reached, "the power service never waited for only {what}");
    }

    pub fn snapshot(&self) -> PowerState {
        self.observation.lock().unwrap().clone()
    }

    pub fn set_active(&self, active: bool) {
        self.desired.set_active(active);
    }

    pub fn submit(&self, operation: PowerOperation) -> bool {
        if matches!(operation, PowerOperation::ChargeThreshold { .. })
            && validate_power_operation(&operation).is_err()
        {
            return false;
        }
        if let Some(request) = operation.request() {
            if !self.results.reserve(request) {
                return false;
            }
        }
        if matches!(operation, PowerOperation::ChargeThreshold { .. })
            && !self.desired.active.load(Ordering::Acquire)
        {
            let result = PowerResult {
                request: operation.request().unwrap(),
                outcome: PowerOutcome::Unavailable,
            };
            self.results.complete(result);
            self.observation.lock().unwrap().last_result = Some(result);
            self.published.notify();
            return true;
        }
        let request = operation.request();
        let submitted = self
            .commands
            .try_send(QueuedOperation {
                operation,
                charge_epoch: self.desired.charge_epoch.load(Ordering::Acquire),
            })
            .is_ok();
        if submitted {
            self.desired.changed.notify();
        } else if let Some(request) = request {
            self.results.discard(request);
        }
        submitted
    }

    pub fn take_results(&self) -> Vec<PowerResult> {
        self.results.drain()
    }

    pub fn publications(&self) -> Arc<seeddesk_wait::Wake> {
        self.published
            .subscribe()
            .expect("watch the power service's publications")
    }
}

impl Drop for PowerMonitor {
    fn drop(&mut self) {
        self.desired.stop();
    }
}

fn bus_path() -> PathBuf {
    #[cfg(feature = "fault-injection")]
    if let Some(path) = std::env::var_os("SEEDDESK_TEST_POWER_BUS") {
        return path.into();
    }
    "/run/dbus/system_bus_socket".into()
}

fn backlight_root() -> PathBuf {
    "/sys/class/backlight".into()
}

#[derive(Clone)]
enum Query {
    Manager,
    ActivatePower,
    PowerOwner,
    Battery,
    Supply,
    Critical,
    Capability(SleepMode),
    Interface,
    Inhibitors,
    Session,
    LockedHint,
    /// The logins logind keeps, asked for when the lock screen went up.
    Sessions,
    /// `Lock` for another login of this account on the seat, named by id.
    LockOther(String),
    Delay,
    Lid,
    PowerKey,
    BlockSleep,
    BlockIdle,
    Suspend(PowerOperation),
    Brightness(PowerOperation),
}

/// logind keeps the acquiring helper's PID on the inhibitor even after exit; store it for the fd's
/// lifetime.
struct HeldInhibitor {
    _fd: OwnedFd,
    pid: u32,
}

#[derive(Default)]
struct InhibitorClient {
    user: Option<UserBus>,
    pending: BTreeMap<u32, Pending>,
    retry: Option<Instant>,
    unavailable_logged: bool,
    refused: BTreeSet<PowerInhibitor>,
}

impl InhibitorClient {
    fn unavailable(&mut self, error: &dyn std::fmt::Display) {
        if !self.unavailable_logged {
            tracing::warn!(event = "power_inhibitor_service_unavailable", %error,
                "held inhibitors and power observations remain available");
            self.unavailable_logged = true;
        }
        self.user.take();
        self.pending.clear();
        self.retry = Some(crate::clock::behaviour() + RECONNECT_RETRY);
    }

    fn bus(&self) -> Option<&Connection> {
        self.user.as_ref().map(|user| &user.bus)
    }

    fn flush(&mut self) {
        if let Some(user) = &mut self.user {
            if let Err(error) = user.bus.flush() {
                self.unavailable(&error);
            }
        }
    }

    fn receive(&mut self) -> Vec<Message> {
        let result: Result<Vec<Message>> = (|| {
            let Some(user) = &mut self.user else {
                return Ok(Vec::new());
            };
            user.bus.flush()?;
            let messages = user.bus.receive()?;
            ensure!(!user.bus.is_closed(), "the inhibitor bus closed");
            Ok(messages)
        })();
        match result {
            Ok(messages) => messages,
            Err(error) => {
                self.unavailable(&error);
                Vec::new()
            }
        }
    }

    fn send(&mut self, path: &Path, identity: BusIdentity, query: Query, call: Message) {
        self.send_with(query, call, || UserBus::open(path, identity));
    }

    fn send_with(&mut self, query: Query, call: Message, open: impl FnOnce() -> Result<UserBus>) {
        if self.user.is_none() {
            if self
                .retry
                .is_some_and(|retry| crate::clock::behaviour() < retry)
            {
                return;
            }
            match open() {
                Ok(user) => {
                    self.user = Some(user);
                    self.retry = None;
                    self.unavailable_logged = false;
                }
                Err(error) => {
                    self.unavailable(&error);
                    return;
                }
            }
        }
        if let Err(error) = send(
            &mut self.user.as_mut().unwrap().bus,
            &mut self.pending,
            query,
            call,
        ) {
            self.unavailable(&error);
        }
    }

    fn refused(&mut self, kind: PowerInhibitor, error: &dyn std::fmt::Display) {
        if self.refused.insert(kind) {
            tracing::warn!(event = "power_inhibitor_refused", ?kind, %error,
                "the requested inhibitor is missing");
        }
    }

    fn held(&mut self, kind: PowerInhibitor, message: &Message) -> Option<HeldInhibitor> {
        match received_fd(message) {
            Ok(fd) => {
                self.refused.remove(&kind);
                Some(HeldInhibitor {
                    _fd: fd,
                    pid: self.user.as_ref()?.pid,
                })
            }
            Err(error) => {
                self.refused(kind, &error);
                None
            }
        }
    }
}

impl Query {
    /// The query's name in the journal; never a device, login or request it names.
    fn name(&self) -> &'static str {
        match self {
            Self::Manager => "manager_properties",
            Self::ActivatePower => "start_upower",
            Self::PowerOwner => "upower_owner",
            Self::Battery => "battery",
            Self::Supply => "supply",
            Self::Critical => "critical_action",
            Self::Capability(SleepMode::Suspend) => "can_suspend",
            Self::Capability(SleepMode::Hibernate) => "can_hibernate",
            Self::Capability(SleepMode::SuspendThenHibernate) => "can_suspend_then_hibernate",
            Self::Interface => "manager_interface",
            Self::Inhibitors => "list_inhibitors",
            Self::Session => "login",
            Self::LockedHint => "locked_hint",
            Self::Sessions => "list_logins",
            Self::LockOther(_) => "lock_other_login",
            Self::Delay => "take_sleep_delay",
            Self::Lid => "take_lid",
            Self::PowerKey => "take_power_key",
            Self::BlockSleep => "block_sleep",
            Self::BlockIdle => "block_idle",
            Self::Suspend(_) => "sleep",
            Self::Brightness(_) => "brightness",
        }
    }

    fn inhibitor(&self) -> Option<PowerInhibitor> {
        match self {
            Self::Delay => Some(PowerInhibitor::SleepDelay),
            Self::Lid => Some(PowerInhibitor::Lid),
            Self::PowerKey => Some(PowerInhibitor::PowerKey),
            Self::BlockSleep => Some(PowerInhibitor::Sleep),
            Self::BlockIdle => Some(PowerInhibitor::Idle),
            _ => None,
        }
    }
}

struct Pending {
    query: Query,
    sent: Instant,
    deadline: Instant,
    /// The deadline passed and was dealt with; a late answer still counts.
    expired: bool,
}

impl Pending {
    fn new(query: Query) -> Self {
        Self {
            query,
            sent: POWER_SERVICE_CALL.now(),
            deadline: POWER_SERVICE_CALL.deadline(CALL_TIMEOUT),
            expired: false,
        }
    }

    fn waited_ms(&self) -> u64 {
        let waited = POWER_SERVICE_CALL
            .now()
            .saturating_duration_since(self.sent);
        u64::try_from(waited.as_millis()).unwrap_or(u64::MAX)
    }

    fn asks_about(&self, mode: SleepMode) -> bool {
        matches!(self.query, Query::Capability(asked) if asked == mode)
    }
}

fn suspend_pending(pending: &BTreeMap<u32, Pending>) -> bool {
    pending
        .values()
        .any(|call| matches!(call.query, Query::Suspend(_)))
}

/// What passed its deadline unanswered.
#[derive(Debug, Default, PartialEq, Eq)]
struct Overdue {
    /// Questions about sleep modes. They wait behind polkit, so a slow answer says nothing about
    /// whether logind would still announce a sleep.
    capabilities: Vec<SleepMode>,
    /// Anything else: logind or the bus no longer answers.
    other: Option<&'static str>,
}

/// Names every query whose deadline passed, once, and keeps it: its late answer still counts.
/// PrepareForSleep resets the sleep call's deadline while other queries still time out.
fn take_overdue(pending: &mut BTreeMap<u32, Pending>, preparing: bool) -> Overdue {
    let mut overdue = Overdue::default();
    for call in pending.values_mut().filter(|call| !call.expired) {
        if preparing && matches!(call.query, Query::Suspend(_)) {
            call.deadline = POWER_SERVICE_CALL.deadline(CALL_TIMEOUT);
        }
        if !POWER_SERVICE_CALL.expired(call.deadline) {
            continue;
        }
        call.expired = true;
        tracing::warn!(
            event = "power_query_expired",
            query = call.query.name(),
            waited_ms = call.waited_ms()
        );
        match call.query {
            Query::Capability(mode) => overdue.capabilities.push(mode),
            _ => overdue.other = overdue.other.or(Some(call.query.name())),
        }
    }
    overdue
}

/// Asks logind whether it offers `mode`, unless that question already awaits its answer.
fn ask_sleep_mode(
    bus: &mut Connection,
    pending: &mut BTreeMap<u32, Pending>,
    mode: SleepMode,
) -> Result<()> {
    if pending
        .values()
        .any(|call| call.asks_about(mode) && !call.expired)
    {
        return Ok(());
    }
    pending.retain(|_, call| !call.asks_about(mode));
    send(
        bus,
        pending,
        Query::Capability(mode),
        manager(sleep_methods(mode).0),
    )
}

fn send(
    bus: &mut Connection,
    pending: &mut BTreeMap<u32, Pending>,
    query: Query,
    call: Message,
) -> Result<()> {
    let serial = bus.send(call)?;
    pending.insert(serial, Pending::new(query));
    Ok(())
}

fn manager(method: &str) -> Message {
    Message::call(LOGIN, LOGIN_PATH, MANAGER, method)
}

fn inhibit(what: &str, mode: &str) -> Message {
    manager("Inhibit").with_body(vec![
        Value::Str(what.into()),
        Value::Str("SeedDesk".into()),
        Value::Str("Protect the active session and respect application requests".into()),
        Value::Str(mode.into()),
    ])
}

fn properties(service: &str, path: &str, interface: &str) -> Message {
    Message::call(service, path, PROPERTIES_INTERFACE, "GetAll")
        .with_body(vec![Value::Str(interface.into())])
}

struct PowerWaitBound {
    behaviour: crate::clock::Until,
    call_deadline: Option<Instant>,
    charge_deadline: Option<Instant>,
}

impl seeddesk_wait::Bound for PowerWaitBound {
    fn remaining(&self) -> Option<Duration> {
        let mut remaining = self.behaviour.remaining()?;
        if let Some(deadline) = self.call_deadline {
            if POWER_SERVICE_CALL.expired(deadline) {
                return None;
            }
            remaining = remaining.min(deadline.saturating_duration_since(POWER_SERVICE_CALL.now()));
        }
        if let Some(deadline) = self.charge_deadline {
            if charge_threshold::CALL.expired(deadline) {
                return None;
            }
            remaining =
                remaining.min(deadline.saturating_duration_since(charge_threshold::CALL.now()));
        }
        Some(remaining)
    }

    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
        self.behaviour.moved()
    }
}

fn run(
    (desired, woken): (&Desired, &seeddesk_wait::Wake),
    requests: &LoginRequests,
    (shared, published): (&Mutex<PowerState>, &seeddesk_wait::Signal),
    results: &PowerResults,
    commands: &Receiver<QueuedOperation>,
    connection: &mut PowerConnection,
    services: (&Path, &Path, BusIdentity),
) -> Result<()> {
    let (bus_path, backlight_root, identity) = services;
    let PowerConnection {
        epoch,
        resume,
        delay,
        delay_missing,
        user_bus,
        greeter_sent,
        sleep_requests,
        brightness_requests,
        charge,
    } = connection;
    let uid = unsafe { libc::geteuid() };
    let mut bus = Connection::open(bus_path, uid)?;
    for rule in [
        "type='signal',sender='org.freedesktop.login1',path='/org/freedesktop/login1',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
        "type='signal',sender='org.freedesktop.login1',path='/org/freedesktop/login1',interface='org.freedesktop.login1.Manager',member='SessionRemoved'",
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.freedesktop.login1'",
        "type='signal',sender='org.freedesktop.login1',path='/org/freedesktop/login1',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
        "type='signal',sender='org.freedesktop.UPower',path_namespace='/org/freedesktop/UPower',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
    ] {
        let serial = bus.send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![Value::Str(rule.into())]))?;
        bus.await_reply(serial)?;
    }
    let serial = bus.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
            .with_body(vec![Value::Str(LOGIN.into())]),
    )?;
    let reply = bus.await_reply(serial)?;
    if reply.sender.as_deref() != Some(BUS_SERVICE) {
        bail!("power authority lookup came from an unexpected sender");
    }
    let mut power_owner: Option<String> = None;
    let owner = reply
        .body
        .first()
        .and_then(Value::as_str)
        .context("logind has no bus owner")?
        .to_owned();
    let mut pending = BTreeMap::new();
    let mut lid: Option<HeldInhibitor> = None;
    let mut power_key: Option<HeldInhibitor> = None;
    let mut block_sleep: Option<HeldInhibitor> = None;
    let mut block_idle: Option<HeldInhibitor> = None;
    let mut next_poll = crate::clock::behaviour();
    let mut delay_retry = crate::clock::behaviour();
    let mut lid_retry = crate::clock::behaviour();
    let mut power_key_retry = crate::clock::behaviour();
    let mut block_retry = crate::clock::behaviour();
    let mut idle_retry = crate::clock::behaviour();
    let mut state = PowerState {
        connected: true,
        sleep_epoch: *epoch,
        resume_serial: *resume,
        ..PowerState::default()
    };
    let mut inhibitors_known = false;
    // Warned once per outage of logind's inhibitor list, again only after a
    // successful reading.
    let mut inventory_warned = false;
    let mut can_sleep = SleepCapabilities::default();
    let mut questions = SleepQuestions::new(desired.sleep_questions.load(Ordering::Acquire));
    let mut flags_supported = SleepCapabilities::default();
    let mut last_published = PowerState::default();
    // The last epoch the session's protection was asked for, once each.
    let mut protected = *epoch;
    let mut renewed_resume = *resume;
    // The login's own object, once logind named it, and the locked hint last
    // told it; a new connection tells it again.
    let mut login_path: Option<String> = None;
    let mut login_retry = crate::clock::behaviour();
    let mut locked_sent: Option<bool> = None;
    // Whether the account's other logins on the seat were asked to lock for
    // the lock screen standing now; a new connection asks again.
    let mut others_locked = false;
    // Backlight requests admitted before logind named the login's object.
    let mut awaiting_login: Vec<PowerOperation> = Vec::new();
    *charge = Some(charge_threshold::Client::start(
        &mut bus,
        charge_threshold::CALL.now(),
    )?);
    let charge = charge.as_mut().unwrap();
    while !desired.stopped.load(Ordering::Acquire) {
        // Clear before sampling desired state, commands, and checkpoints so
        // any concurrent mutation leaves `woken` readable for the wait below.
        let _ = woken.clear();
        if desired.stopped.load(Ordering::Acquire) {
            break;
        }
        #[cfg(test)]
        let checkpoint = desired.checkpoint.lock().unwrap().take();
        charge.step(
            &mut bus,
            desired.charge_admission(state.preparing || !sleep_requests.is_empty()),
            charge_threshold::CALL.now(),
        )?;
        bus.flush()?;
        let messages = bus
            .receive()?
            .into_iter()
            .map(|m| (false, m))
            .chain(user_bus.receive().into_iter().map(|m| (true, m)));
        for (from_user, message) in messages {
            if !from_user
                && charge.message(
                    &mut bus,
                    &message,
                    desired.charge_admission(state.preparing || !sleep_requests.is_empty()),
                    charge_threshold::CALL.now(),
                )?
            {
                continue;
            }
            let pending = if from_user {
                &mut user_bus.pending
            } else {
                &mut pending
            };
            if message.kind == MessageKind::Signal
                && message.sender.as_deref() == Some(BUS_SERVICE)
                && message.is(BUS_INTERFACE, "NameOwnerChanged")
            {
                bail!("logind restarted; renew power capabilities");
            }
            if message.kind == MessageKind::Signal
                && message.sender.as_deref() == Some(owner.as_str())
                && message.path.as_deref() == Some(LOGIN_PATH)
                && message.is(MANAGER, "PrepareForSleep")
            {
                if let [Value::Bool(preparing)] = message.body.as_slice() {
                    transition(&mut state, *preparing, epoch, resume);
                }
            }
            if message.kind == MessageKind::Signal
                && message.sender.as_deref() == Some(owner.as_str())
                && message.path.as_deref() == Some(LOGIN_PATH)
                && message.is(MANAGER, "SessionRemoved")
            {
                // Policy can withhold sleep while another account is logged in.
                questions.recheck = true;
            }
            if message.kind == MessageKind::Signal
                && message.sender.as_deref() == Some(owner.as_str())
                && login_path.is_some()
                && message.path.as_deref() == login_path.as_deref()
            {
                // A request changes no observed state, so it is published on
                // its own: the broker's loop wakes only for publications.
                if message.is(SESSION, "Lock") {
                    requests.record_lock();
                    published.notify();
                } else if message.is(SESSION, "Unlock") {
                    requests.record_unlock();
                    published.notify();
                }
            }
            if message.kind == MessageKind::Signal
                && message.is(PROPERTIES_INTERFACE, "PropertiesChanged")
                && (message.sender.as_deref() == Some(owner.as_str())
                    || (power_owner.is_some()
                        && message.sender.as_deref() == power_owner.as_deref()))
            {
                next_poll = next_poll.min(crate::clock::behaviour() + Duration::from_millis(100));
            }
            let Some(serial) = message.reply_serial else {
                continue;
            };
            let Some(call) = pending.get(&serial) else {
                continue;
            };
            let expected = match call.query {
                Query::ActivatePower | Query::PowerOwner => Some(BUS_SERVICE),
                Query::Battery | Query::Supply | Query::Critical => power_owner.as_deref(),
                _ => Some(owner.as_str()),
            };
            if !trusted_power_reply(&message, expected) {
                continue;
            }
            let call = pending
                .remove(&serial)
                .expect("the authenticated reply is pending");
            if call.waited_ms() >= SLOW_QUERY.as_millis() as u64 {
                tracing::warn!(
                    event = "power_query_slow",
                    query = call.query.name(),
                    waited_ms = call.waited_ms()
                );
            }
            if message.kind == MessageKind::Error {
                if let Some(kind) = call.query.inhibitor() {
                    user_bus.refused(kind, &message.error_name.as_deref().unwrap_or("unknown"));
                    continue;
                }
                match call.query {
                    query @ (Query::ActivatePower | Query::PowerOwner) => {
                        power_owner = None;
                        state.on_battery = None;
                        state.battery_percent = None;
                        state.battery_warning = 0;
                        state.charging = false;
                        state.critical_action = CriticalPowerAction::Unknown;
                        if matches!(query, Query::PowerOwner)
                            && message.error_name.as_deref()
                                == Some("org.freedesktop.DBus.Error.NameHasNoOwner")
                        {
                            send(
                                &mut bus,
                                pending,
                                Query::ActivatePower,
                                Message::call(
                                    BUS_SERVICE,
                                    BUS_PATH,
                                    BUS_INTERFACE,
                                    "StartServiceByName",
                                )
                                .with_body(vec![Value::Str(UPOWER.into()), Value::Uint32(0)]),
                            )?;
                        }
                    }
                    Query::Suspend(operation) => {
                        // Capability previously said yes, so refusal here means a change since:
                        // another account's inhibitor or login that host policy forbids this
                        // account from overriding.
                        let outcome = match message.error_name.as_deref() {
                            Some(
                                "org.freedesktop.login1.BlockedByInhibitorLock"
                                | "org.freedesktop.DBus.Error.AccessDenied"
                                | "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
                            ) => PowerOutcome::Inhibited,
                            Some(
                                "org.freedesktop.DBus.Error.UnknownMethod"
                                | "org.freedesktop.DBus.Error.NotSupported",
                            ) => PowerOutcome::Unavailable,
                            _ => PowerOutcome::Failed,
                        };
                        record_result(&mut state, results, published, &operation, outcome);
                        sleep_requests.remove(&operation.request().expect("a sleep request"));
                    }
                    Query::Brightness(operation) => {
                        tracing::warn!(
                            event = "session_brightness_refused",
                            error = message.error_name.as_deref().unwrap_or("unknown")
                        );
                        brightness_requests.remove(&operation.request().expect("a request"));
                        record_result(
                            &mut state,
                            results,
                            published,
                            &operation,
                            PowerOutcome::Failed,
                        );
                        state.backlights = read_backlights(backlight_root);
                    }
                    Query::Capability(mode) => {
                        can_sleep.set(mode, false);
                        if message.error_name.as_deref()
                            == Some("org.freedesktop.DBus.Error.UnknownMethod")
                        {
                            questions.answer(mode, Some("na"));
                        } else {
                            questions.failed(mode);
                        }
                    }
                    Query::Interface => flags_supported = SleepCapabilities::default(),
                    Query::Battery => {
                        state.battery_percent = None;
                        state.battery_warning = 0;
                    }
                    Query::Supply => state.on_battery = None,
                    Query::Critical => state.critical_action = CriticalPowerAction::Unknown,
                    Query::Inhibitors => inventory_unavailable(
                        &mut state,
                        &mut inventory_warned,
                        message.error_name.as_deref().unwrap_or("unknown"),
                    ),
                    Query::Manager => {
                        state.lid_closed = None;
                        state.docked = None;
                    }
                    Query::Session => {
                        login_retry = crate::clock::behaviour() + POLL;
                        for operation in awaiting_login.drain(..) {
                            brightness_requests.remove(&operation.request().expect("a request"));
                            record_result(
                                &mut state,
                                results,
                                published,
                                &operation,
                                PowerOutcome::Unavailable,
                            );
                        }
                    }
                    Query::LockedHint => {
                        tracing::warn!(
                            event = "login_locked_hint_refused",
                            error = message.error_name.as_deref().unwrap_or("unknown"),
                            "the machine was not told whether this login is locked"
                        );
                    }
                    Query::Sessions => {
                        tracing::warn!(
                            event = "other_logins_unlisted",
                            error = message.error_name.as_deref().unwrap_or("unknown"),
                            "the account's other logins on this seat could not be found to lock them"
                        );
                    }
                    Query::LockOther(id) => {
                        tracing::warn!(
                            event = "other_login_lock_refused",
                            session = %id,
                            error = message.error_name.as_deref().unwrap_or("unknown"),
                            "another login of this account on this seat was not locked"
                        );
                    }
                    _ => {}
                }
                continue;
            }
            match call.query {
                Query::ActivatePower => {
                    next_poll =
                        next_poll.min(crate::clock::behaviour() + Duration::from_millis(100));
                }
                Query::PowerOwner => {
                    power_owner = message
                        .body
                        .first()
                        .and_then(Value::as_str)
                        .filter(|owner| owner.starts_with(':'))
                        .map(str::to_owned);
                    if power_owner.is_some() {
                        for (query, call) in [
                            (Query::Supply, properties(UPOWER, UPOWER_PATH, UPOWER)),
                            (
                                Query::Battery,
                                properties(UPOWER, BATTERY, "org.freedesktop.UPower.Device"),
                            ),
                            (
                                Query::Critical,
                                Message::call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction"),
                            ),
                        ] {
                            send(&mut bus, pending, query, call)?;
                        }
                    }
                }
                Query::Delay => {
                    *delay = user_bus.held(PowerInhibitor::SleepDelay, &message);
                    if delay.is_some() {
                        let missing_ms = delay_missing.take().map(|since| {
                            let missing =
                                crate::clock::behaviour().saturating_duration_since(since);
                            u64::try_from(missing.as_millis()).unwrap_or(u64::MAX)
                        });
                        tracing::info!(event = "power_sleep_delay_acquired", missing_ms);
                    }
                }
                Query::Lid => lid = user_bus.held(PowerInhibitor::Lid, &message),
                Query::PowerKey => power_key = user_bus.held(PowerInhibitor::PowerKey, &message),
                Query::BlockSleep => block_sleep = user_bus.held(PowerInhibitor::Sleep, &message),
                Query::BlockIdle => block_idle = user_bus.held(PowerInhibitor::Idle, &message),
                Query::Suspend(operation) => {
                    record_result(
                        &mut state,
                        results,
                        published,
                        &operation,
                        PowerOutcome::Accepted,
                    );
                    sleep_requests.remove(&operation.request().expect("a sleep request"));
                }
                Query::Brightness(operation) => {
                    brightness_requests.remove(&operation.request().expect("a request"));
                    record_result(
                        &mut state,
                        results,
                        published,
                        &operation,
                        PowerOutcome::Accepted,
                    );
                    state.backlights = read_backlights(backlight_root);
                }
                Query::Capability(mode) => {
                    let answer = message.body.first().and_then(Value::as_str);
                    can_sleep.set(mode, questions.answer(mode, answer));
                }
                Query::Interface => {
                    // Older logind lacks *WithFlags sleep capability calls.
                    for mode in SLEEP_MODES {
                        flags_supported.set(
                            mode,
                            message
                                .body
                                .first()
                                .and_then(Value::as_str)
                                .is_some_and(|xml| supports_inhibited_sleep(xml, mode)),
                        );
                    }
                }
                Query::Manager => {
                    let values = message.body.first().context("missing logind properties")?;
                    state.lid_closed = boolean(values.entry("LidClosed"));
                    state.docked = boolean(values.entry("Docked"));
                    let blocked = values
                        .entry("BlockInhibited")
                        .and_then(Value::as_str)
                        .is_some_and(|what| what.split(':').any(|what| what == "sleep"));
                    questions.follow_blockers(blocked);
                    if let Some(preparing) = boolean(values.entry("PreparingForSleep")) {
                        transition(&mut state, preparing, epoch, resume);
                    }
                }
                Query::Supply => {
                    let values = message
                        .body
                        .first()
                        .context("missing power supply properties")?;
                    state.on_battery = boolean(values.entry("OnBattery"));
                }
                Query::Battery => read_battery(&mut state, message.body.first()),
                Query::Critical => {
                    state.critical_action =
                        critical_action(message.body.first().and_then(Value::as_str))
                }
                Query::Session => {
                    let path = match message.body.as_slice() {
                        [Value::ObjectPath(path)] => path.clone(),
                        _ => bail!("logind named no object for this desktop's login"),
                    };
                    ensure!(
                        valid_login_object(&path),
                        "logind named an unexpected object for this desktop's login"
                    );
                    // Only this login's own requests: a lock for another
                    // login on the seat is that login's business.
                    bus.send(
                        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(
                            vec![Value::Str(format!(
                                "type='signal',sender='{LOGIN}',path='{path}',interface='{SESSION}'"
                            ))],
                        ),
                    )?;
                    login_path = Some(path);
                }
                Query::LockedHint => {}
                Query::Sessions => {
                    // The lock may have been lifted while logind answered:
                    // the person is back, and nothing is left to lock for.
                    if desired.locked.load(Ordering::Acquire) {
                        if let Some(own) = desired.login.get() {
                            for (id, path) in other_logins(&message, own, uid) {
                                send(
                                    &mut bus,
                                    pending,
                                    Query::LockOther(id),
                                    Message::call(LOGIN, &path, SESSION, "Lock"),
                                )?;
                            }
                        }
                    }
                }
                Query::LockOther(id) => {
                    tracing::info!(event = "other_login_locked", session = %id);
                }
                Query::Inhibitors => {
                    let mut own_pids = [
                        delay.as_ref(),
                        lid.as_ref(),
                        block_sleep.as_ref(),
                        block_idle.as_ref(),
                        power_key.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    .map(|held| held.pid)
                    .collect::<Vec<_>>();
                    if let Some(user) = &user_bus.user {
                        own_pids.push(user.pid);
                    }
                    match read_inhibitors(&message, &own_pids, uid) {
                        Ok((other_lid, sleep, idle, other_power_key)) => {
                            state.other_lid_owner = other_lid;
                            state.sleep_inhibited = sleep;
                            state.idle_inhibited = idle;
                            state.other_power_key_owner = other_power_key;
                            inhibitors_known = true;
                            inventory_warned = false;
                        }
                        Err(error) => inventory_unavailable(
                            &mut state,
                            &mut inventory_warned,
                            &format!("{error:#}"),
                        ),
                    }
                }
            }
        }
        if bus.is_closed() {
            bail!("system bus connection closed");
        }
        // An inhibitor waits behind polkit as well. Its late answer is the soonest it can be held,
        // and one no longer wanted is let go below, so the request is never given up on.
        take_overdue(&mut user_bus.pending, false);
        let overdue = take_overdue(&mut pending, state.preparing);
        if let Some(query) = overdue.other {
            bail!("power service did not answer {query} in time");
        }
        for mode in overdue.capabilities {
            can_sleep.set(mode, false);
            questions.failed(mode);
        }

        if state.preparing || state.resume_serial != renewed_resume {
            if let Some(operation) = questions.slept() {
                sleep_requests.remove(&operation.request().expect("a sleep request"));
                record_result(
                    &mut state,
                    results,
                    published,
                    &operation,
                    PowerOutcome::Busy,
                );
            }
        }
        if state.preparing
            && desired.prepared.load(Ordering::Acquire) == state.sleep_epoch
            && delay.take().is_some()
        {
            *delay_missing = Some(crate::clock::behaviour());
            tracing::info!(
                event = "power_sleep_delay_released",
                "the session is locked, so the machine may sleep"
            );
        }
        if state.resume_serial != renewed_resume {
            renewed_resume = state.resume_serial;
            delay_retry = crate::clock::behaviour();
            questions.due = true;
        }
        let needs = |kind: fn(&Query) -> bool| !user_bus.pending.values().any(|p| kind(&p.query));
        if !state.preparing
            && delay.is_none()
            && crate::clock::behaviour() >= delay_retry
            && needs(|q| matches!(q, Query::Delay))
        {
            delay_retry = crate::clock::behaviour() + POLL;
            user_bus.send(bus_path, identity, Query::Delay, inhibit("sleep", "delay"));
        }
        let active = desired.active.load(Ordering::Acquire);
        let claim_power_key = active && inhibitors_known && !state.other_power_key_owner;
        if !claim_power_key {
            power_key.take();
        }
        if claim_power_key
            && power_key.is_none()
            && crate::clock::behaviour() >= power_key_retry
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::PowerKey))
        {
            power_key_retry = crate::clock::behaviour() + POLL;
            user_bus.send(
                bus_path,
                identity,
                Query::PowerKey,
                inhibit("handle-power-key", "block"),
            );
        }
        let claim = active
            && desired.claim_lid.load(Ordering::Acquire)
            && inhibitors_known
            && state.lid_closed.is_some()
            && state.on_battery.is_some()
            && !state.other_lid_owner;
        if !claim {
            lid.take();
        }
        if claim
            && lid.is_none()
            && crate::clock::behaviour() >= lid_retry
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::Lid))
        {
            lid_retry = crate::clock::behaviour() + POLL;
            user_bus.send(
                bus_path,
                identity,
                Query::Lid,
                inhibit("handle-lid-switch", "block"),
            );
        }
        let inhibited = desired.sleep_inhibited.load(Ordering::Acquire);
        if !inhibited {
            block_sleep.take();
        }
        if inhibited
            && block_sleep.is_none()
            && crate::clock::behaviour() >= block_retry
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::BlockSleep))
        {
            block_retry = crate::clock::behaviour() + POLL;
            user_bus.send(
                bus_path,
                identity,
                Query::BlockSleep,
                inhibit("sleep", "block"),
            );
        }
        if !desired.idle_inhibited.load(Ordering::Acquire) {
            block_idle.take();
        } else if block_idle.is_none()
            && crate::clock::behaviour() >= idle_retry
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::BlockIdle))
        {
            idle_retry = crate::clock::behaviour() + POLL;
            user_bus.send(
                bus_path,
                identity,
                Query::BlockIdle,
                inhibit("idle", "block"),
            );
        }
        if login_path.is_none()
            && crate::clock::behaviour() >= login_retry
            && !pending.values().any(|p| matches!(p.query, Query::Session))
        {
            if let Some(login) = desired.login.get() {
                login_retry = crate::clock::behaviour() + POLL;
                send(
                    &mut bus,
                    &mut pending,
                    Query::Session,
                    manager("GetSession").with_body(vec![Value::Str(login.clone())]),
                )?;
            }
        }
        if let Some(path) = &login_path {
            let locked = desired.locked.load(Ordering::Acquire);
            if locked_sent != Some(locked) {
                locked_sent = Some(locked);
                send(
                    &mut bus,
                    &mut pending,
                    Query::LockedHint,
                    Message::call(LOGIN, path, SESSION, "SetLockedHint")
                        .with_body(vec![Value::Bool(locked)]),
                )?;
            }
        }
        // Lock other same-account logins on this seat so Ctrl+Alt+F<n> cannot bypass the lock.
        if !desired.locked.load(Ordering::Acquire) {
            others_locked = false;
        } else if !others_locked
            && desired.login.get().is_some()
            && !pending.values().any(|p| matches!(p.query, Query::Sessions))
        {
            others_locked = true;
            send(
                &mut bus,
                &mut pending,
                Query::Sessions,
                manager("ListSessions"),
            )?;
        }
        let greeter_wanted = desired.greeter_requests.load(Ordering::Acquire);
        if greeter_wanted > *greeter_sent {
            *greeter_sent = greeter_wanted;
            if let Some(seat) = desired.greeter_seat.get() {
                // DisplayManager replies from an unpredictable bus name, so do not wait on a reply.
                bus.send(Message::call(
                    DISPLAY_MANAGER,
                    seat,
                    DISPLAY_MANAGER_SEAT,
                    "SwitchToGreeter",
                ))?;
            }
        }
        state.missing_inhibitors = [
            (
                !state.preparing && delay.is_none(),
                PowerInhibitor::SleepDelay,
            ),
            (claim && lid.is_none(), PowerInhibitor::Lid),
            (inhibited && block_sleep.is_none(), PowerInhibitor::Sleep),
            (
                desired.idle_inhibited.load(Ordering::Acquire) && block_idle.is_none(),
                PowerInhibitor::Idle,
            ),
            (
                claim_power_key && power_key.is_none(),
                PowerInhibitor::PowerKey,
            ),
        ]
        .into_iter()
        .filter_map(|(missing, kind)| missing.then_some(kind))
        .collect();
        state.sleep_delay = delay.is_some();
        can_sleep.publish(&flags_supported, &mut state);
        state.lid_owned = lid.is_some();
        state.power_key_owned = power_key.is_some();
        state.session_active = active;
        if let Some(operation) = questions.answered.take() {
            let mode = operation.sleep_mode().expect("a closed sleep operation");
            let refusal = if questions.unanswered.contains(&mode) {
                Some(PowerOutcome::Failed)
            } else {
                sleep_refusal(
                    &state,
                    mode,
                    inhibitors_known,
                    inhibited,
                    suspend_pending(&pending),
                )
            };
            if let Some(outcome) = refusal {
                sleep_requests.remove(&operation.request().expect("a sleep request"));
                record_result(&mut state, results, published, &operation, outcome);
            } else {
                // Flag 1 honours all-account inhibitors while same-account locks are
                // checked via inventory.
                send(
                    &mut bus,
                    &mut pending,
                    Query::Suspend(operation),
                    manager(sleep_methods(mode).1).with_body(vec![Value::Uint64(1)]),
                )?;
            }
        }
        let asked = desired.sleep_questions.load(Ordering::Acquire);
        questions.due |= asked != questions.asked;
        questions.asked = asked;
        questions.follow_active(active);
        let outstanding = pending
            .values()
            .any(|call| matches!(call.query, Query::Capability(_)) && !call.expired);
        if !state.preparing && questions.take_due(outstanding) {
            questions.retry = crate::clock::behaviour() + CAPABILITY_RETRY;
            for mode in SLEEP_MODES {
                ask_sleep_mode(&mut bus, &mut pending, mode)?;
            }
        }
        while let Ok(QueuedOperation {
            operation,
            charge_epoch,
        }) = commands.try_recv()
        {
            match &operation {
                PowerOperation::ChargeThreshold {
                    request,
                    device,
                    enabled,
                } => {
                    let admission =
                        desired.charge_admission(state.preparing || !sleep_requests.is_empty());
                    if charge_epoch != admission.epoch {
                        record_result(
                            &mut state,
                            results,
                            published,
                            &operation,
                            PowerOutcome::Unavailable,
                        );
                    } else {
                        charge.submit(
                            &mut bus,
                            *request,
                            device,
                            *enabled,
                            admission,
                            charge_threshold::CALL.now(),
                        )?;
                    }
                }
                PowerOperation::Suspend { .. } | PowerOperation::Sleep { .. } => {
                    let mode = operation.sleep_mode().expect("a closed sleep operation");
                    let outcome = sleep_refusal(
                        &state,
                        mode,
                        inhibitors_known,
                        inhibited,
                        suspend_pending(&pending) || questions.waiting.is_some(),
                    );
                    if let Some(outcome) = outcome {
                        record_result(&mut state, results, published, &operation, outcome);
                    } else {
                        sleep_requests.insert(operation.request().expect("a sleep request"));
                        questions.waiting = Some(operation);
                        ask_sleep_mode(&mut bus, &mut pending, mode)?;
                    }
                }
                PowerOperation::Brightness { .. } => {
                    if !active {
                        record_result(
                            &mut state,
                            results,
                            published,
                            &operation,
                            PowerOutcome::Unavailable,
                        );
                        continue;
                    }
                    if let Some(request) = operation.request() {
                        brightness_requests.insert(request);
                    }
                    awaiting_login.push(operation);
                }
                _ => record_result(
                    &mut state,
                    results,
                    published,
                    &operation,
                    PowerOutcome::Unavailable,
                ),
            }
        }
        if let Some(session) = &login_path {
            for operation in awaiting_login.drain(..) {
                let PowerOperation::Brightness {
                    device, percent, ..
                } = &operation
                else {
                    continue;
                };
                match brightness_target(backlight_root, device, *percent) {
                    Ok((name, value)) => send(
                        &mut bus,
                        &mut pending,
                        Query::Brightness(operation.clone()),
                        set_brightness(session, BACKLIGHT, &name, value),
                    )?,
                    Err(outcome) => {
                        brightness_requests.remove(&operation.request().expect("a request"));
                        record_result(&mut state, results, published, &operation, outcome);
                        state.backlights = read_backlights(backlight_root);
                    }
                }
            }
        } else if desired.login.get().is_none() {
            // No login to ask logind about: nothing sets a backlight.
            for operation in awaiting_login.drain(..) {
                brightness_requests.remove(&operation.request().expect("a request"));
                record_result(
                    &mut state,
                    results,
                    published,
                    &operation,
                    PowerOutcome::Unavailable,
                );
            }
        }
        if crate::clock::behaviour() >= next_poll {
            next_poll = crate::clock::behaviour() + POLL;
            state.backlights = read_backlights(backlight_root);
            for (query, call) in [
                (Query::Manager, properties(LOGIN, LOGIN_PATH, MANAGER)),
                // Check GetNameOwner before D-Bus activation; a running daemon may lack a service
                // file.
                (
                    Query::PowerOwner,
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                        .with_body(vec![Value::Str(UPOWER.into())]),
                ),
                (
                    Query::Interface,
                    Message::call(
                        LOGIN,
                        LOGIN_PATH,
                        "org.freedesktop.DBus.Introspectable",
                        "Introspect",
                    ),
                ),
                (Query::Inhibitors, manager("ListInhibitors")),
            ] {
                send(&mut bus, &mut pending, query, call)?;
            }
        }

        charge.step(
            &mut bus,
            desired.charge_admission(state.preparing || !sleep_requests.is_empty()),
            charge_threshold::CALL.now(),
        )?;
        charge.publish(&mut state.charge_thresholds);
        for result in charge.take_results() {
            state.last_result = Some(result);
            results.complete(result);
            published.notify();
        }
        if state != last_published {
            validate_power_state(&state)?;
            let mut observation = shared.lock().unwrap();
            *observation = state.clone();
            if state.preparing && protected != state.sleep_epoch {
                protected = state.sleep_epoch;
                desired.raise_session_protection(&observation);
            }
            drop(observation);
            published.notify();
            last_published = state.clone();
        }
        #[cfg(test)]
        if let Some(checkpoint) = checkpoint {
            let _ = checkpoint.send(());
        }
        bus.flush()?;
        user_bus.flush();
        if bus.has_buffered_message()
            || user_bus.bus().is_some_and(Connection::has_buffered_message)
        {
            continue;
        }
        let mut next_behaviour = next_poll;
        if !state.preparing
            && delay.is_none()
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::Delay))
        {
            next_behaviour = next_behaviour.min(delay_retry);
        }
        if claim_power_key
            && power_key.is_none()
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::PowerKey))
        {
            next_behaviour = next_behaviour.min(power_key_retry);
        }
        if claim
            && lid.is_none()
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::Lid))
        {
            next_behaviour = next_behaviour.min(lid_retry);
        }
        if inhibited
            && block_sleep.is_none()
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::BlockSleep))
        {
            next_behaviour = next_behaviour.min(block_retry);
        }
        if desired.idle_inhibited.load(Ordering::Acquire)
            && block_idle.is_none()
            && !user_bus
                .pending
                .values()
                .any(|p| matches!(p.query, Query::BlockIdle))
        {
            next_behaviour = next_behaviour.min(idle_retry);
        }
        if login_path.is_none()
            && desired.login.get().is_some()
            && !pending.values().any(|p| matches!(p.query, Query::Session))
        {
            next_behaviour = next_behaviour.min(login_retry);
        }
        if !state.preparing && !questions.unanswered.is_empty() {
            next_behaviour = next_behaviour.min(questions.retry);
        }
        let call_deadline = pending
            .values()
            .filter(|p| !(state.preparing && matches!(p.query, Query::Suspend(_))))
            .chain(user_bus.pending.values())
            .filter(|p| !p.expired)
            .map(|p| p.deadline)
            .min();
        let bound = PowerWaitBound {
            behaviour: crate::clock::behaviour_until(next_behaviour),
            call_deadline,
            charge_deadline: charge.next_deadline(),
        };
        #[cfg(test)]
        desired.outstanding.update(|outstanding| {
            *outstanding = pending
                .values()
                .chain(user_bus.pending.values())
                .filter(|call| !call.expired)
                .map(|call| call.query.name())
                .collect();
        });
        let mut watched: Vec<(BorrowedFd<'_>, seeddesk_wait::Interest)> = Vec::with_capacity(5);
        watched.push((bus.as_fd(), seeddesk_wait::Interest::Readable));
        if bus.wants_write() {
            watched.push((bus.as_fd(), seeddesk_wait::Interest::Writable));
        }
        watched.push((woken.as_fd(), seeddesk_wait::Interest::Readable));
        if let Some(user) = user_bus.bus() {
            watched.push((user.as_fd(), seeddesk_wait::Interest::Readable));
            if user.wants_write() {
                watched.push((user.as_fd(), seeddesk_wait::Interest::Writable));
            }
        }
        let _ = seeddesk_wait::first_ready(&watched, &bound);
    }
    Ok(())
}

/// Returns other logins of `uid` on this seat from logind's ListSessions `a(susso)` (id, uid, user,
/// seat, object); excludes seatless logins (unreachable from this keyboard) and other accounts.
fn other_logins(message: &Message, own: &str, uid: u32) -> Vec<(String, String)> {
    let [Value::Array { items, .. }] = message.body.as_slice() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::Struct(fields) => match fields.as_slice() {
                [Value::Str(id), Value::Uint32(owner), _, Value::Str(seat), Value::ObjectPath(path)]
                    if id != own
                        && *owner == uid
                        && seat == crate::SEAT_NAME
                        && valid_login_object(path) =>
                {
                    Some((id.clone(), path.clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn supports_inhibited_sleep(xml: &str, mode: SleepMode) -> bool {
    if xml.len() > 128 * 1024 {
        return false;
    }
    let name = sleep_methods(mode).1;
    let double = format!("name=\"{name}\"");
    let single = format!("name='{name}'");
    xml.split("<method").skip(1).any(|method| {
        method.split_once('>').is_some_and(|(attributes, _)| {
            attributes
                .split_whitespace()
                .any(|attribute| attribute == double || attribute == single)
        })
    })
}

fn trusted_power_reply(message: &Message, expected: Option<&str>) -> bool {
    match message.kind {
        MessageKind::Error if message.sender.as_deref() == Some(BUS_SERVICE) => true,
        MessageKind::MethodReturn | MessageKind::Error => {
            expected.is_some() && message.sender.as_deref() == expected
        }
        _ => false,
    }
}

fn transition(state: &mut PowerState, preparing: bool, epoch: &mut u64, resume: &mut u64) {
    if state.preparing == preparing {
        return;
    }
    state.preparing = preparing;
    if preparing {
        *epoch = epoch.saturating_add(1);
        state.sleep_epoch = *epoch;
    } else {
        *resume = resume.saturating_add(1);
        state.resume_serial = *resume;
    }
}

fn received_fd(message: &Message) -> Result<OwnedFd> {
    let [Value::UnixFd(index)] = message.body.as_slice() else {
        bail!("inhibitor reply has no descriptor");
    };
    message.unix_fd(*index)
}

fn boolean(value: Option<&Value>) -> Option<bool> {
    match value {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn read_battery(state: &mut PowerState, values: Option<&Value>) {
    state.battery_percent = None;
    state.battery_warning = 0;
    state.charging = false;
    let Some(values) = values else {
        return;
    };
    if boolean(values.entry("IsPresent")) != Some(true) {
        return;
    }
    if let Some(Value::Double(percent)) = values.entry("Percentage") {
        if percent.is_finite() && (0.0..=100.0).contains(percent) {
            state.battery_percent = Some(percent.round() as u8);
        }
    }
    state.charging = matches!(values.entry("State"), Some(Value::Uint32(1)));
    if let Some(Value::Uint32(level)) = values.entry("WarningLevel") {
        state.battery_warning = (*level).min(5);
    }
}

fn critical_action(value: Option<&str>) -> CriticalPowerAction {
    match value {
        Some("PowerOff") => CriticalPowerAction::PowerOff,
        Some("Suspend") => CriticalPowerAction::Suspend,
        Some("Hibernate") => CriticalPowerAction::Hibernate,
        Some("HybridSleep") => CriticalPowerAction::HybridSleep,
        Some("Ignore") => CriticalPowerAction::Ignore,
        _ => CriticalPowerAction::Unknown,
    }
}

/// Keep sleep/lid/power-key claims on list failure, but clear idle_inhibited so stale state cannot
/// hold lock.
fn inventory_unavailable(state: &mut PowerState, warned: &mut bool, reason: &str) {
    state.idle_inhibited = false;
    if !std::mem::replace(warned, true) {
        tracing::warn!(
            event = "inhibitor_inventory_unavailable",
            reason,
            "logind's inhibitor list could not be read; keeping the last known lid, power-key and sleep handling"
        );
    }
}

/// Reads logind inhibitors for `uid`: lid, sleep, and power-key blockers count from every account,
/// while idle blockers count only from `uid` (other accounts have no say over idle
/// lock/blanking/suspend); excludes own helpers.
fn read_inhibitors(
    message: &Message,
    own_pids: &[u32],
    uid: u32,
) -> Result<(bool, bool, bool, bool)> {
    let [Value::Array { element, items }] = message.body.as_slice() else {
        bail!("invalid inhibitor inventory");
    };
    if element != "(ssssuu)" {
        bail!("invalid inhibitor inventory");
    }
    let (mut lid, mut sleep, mut idle, mut power_key) = (false, false, false, false);
    for item in items {
        let Some(
            [Value::Str(what), _, _, Value::Str(mode), Value::Uint32(row_uid), Value::Uint32(pid)],
        ) = item.as_struct()
        else {
            bail!("invalid inhibitor row");
        };
        if mode != "block" && mode != "block-weak" {
            continue;
        }
        for purpose in what.split(':') {
            match purpose {
                "handle-lid-switch" if !own_pids.contains(pid) => lid = true,
                "sleep" if !own_pids.contains(pid) => sleep = true,
                "idle" if *row_uid == uid && !own_pids.contains(pid) => idle = true,
                "handle-power-key" if !own_pids.contains(pid) => power_key = true,
                _ => {}
            }
        }
    }
    Ok((lid, sleep, idle, power_key))
}

fn result(operation: &PowerOperation, outcome: PowerOutcome) -> Option<PowerResult> {
    operation
        .request()
        .map(|request| PowerResult { request, outcome })
}

fn record_result(
    state: &mut PowerState,
    results: &PowerResults,
    published: &seeddesk_wait::Signal,
    operation: &PowerOperation,
    outcome: PowerOutcome,
) {
    if let Some(result) = result(operation, outcome) {
        state.last_result = Some(result);
        if results.complete(result) {
            published.notify();
        }
    }
}
fn backlight(path: &Path) -> Option<(Backlight, u64)> {
    let name = path.file_name()?.to_str()?.to_owned();
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_- .".contains(&b))
    {
        return None;
    }
    let metadata = fs::metadata(path).ok()?;
    let max = fs::read_to_string(path.join("max_brightness"))
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    let current = fs::read_to_string(path.join("brightness"))
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    if max == 0 || max > u32::MAX.into() || current > max {
        return None;
    }
    let kind = match fs::read_to_string(path.join("type")).ok()?.trim() {
        "firmware" => BacklightKind::Firmware,
        "platform" => BacklightKind::Platform,
        "raw" => BacklightKind::Raw,
        _ => return None,
    };
    Some((
        Backlight {
            id: format!("{name}:{}:{}:{max}", metadata.dev(), metadata.ino()),
            name,
            kind,
            percent: ((current * 100 + max / 2) / max) as u8,
        },
        max,
    ))
}

fn read_backlights(root: &Path) -> Vec<Backlight> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut lights = entries
        .take(64)
        .filter_map(|e| backlight(&e.ok()?.path()).map(|(b, _)| b))
        .collect::<Vec<_>>();
    lights.sort_by(|a, b| a.name.cmp(&b.name));
    lights.truncate(16);
    lights
}

/// The backlight `id` names, and the level `percent` of it is, when it still
/// is the backlight that was read: logind is asked for it by name.
fn brightness_target(root: &Path, id: &str, percent: u8) -> Result<(String, u32), PowerOutcome> {
    if !(1..=100).contains(&percent) {
        return Err(PowerOutcome::Failed);
    }
    let Some(light) = read_backlights(root)
        .into_iter()
        .find(|light| light.id == id)
    else {
        return Err(PowerOutcome::DeviceChanged);
    };
    // Pin the directory before revalidation. A name reused by a hotplug
    // between the reading and this check is a different panel.
    let directory =
        fs::File::open(root.join(&light.name)).map_err(|_| PowerOutcome::DeviceChanged)?;
    let Some((observed, max)) = backlight(&root.join(&light.name)) else {
        return Err(PowerOutcome::DeviceChanged);
    };
    let metadata = directory.metadata().map_err(|_| PowerOutcome::Failed)?;
    let pinned_id = format!("{}:{}:{}:{max}", light.name, metadata.dev(), metadata.ino());
    if observed.id != id || pinned_id != id {
        return Err(PowerOutcome::DeviceChanged);
    }
    let value = (max * u64::from(percent) / 100).max(1);
    Ok((
        light.name,
        u32::try_from(value).map_err(|_| PowerOutcome::Failed)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::process::{Child, Command, Stdio};

    struct Children(Vec<Child>);
    impl Drop for Children {
        fn drop(&mut self) {
            for child in &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// What announces a step of a scenario: the fixture rewrites its state
    /// in its directory, where the bus's socket appears too, and the monitor
    /// raises its publications.
    struct Announced {
        fixture: Option<seeddesk_wait::Changes>,
        monitor: Option<Arc<seeddesk_wait::Wake>>,
    }

    impl Announced {
        fn fixture(root: &Path) -> Self {
            Self {
                fixture: Some(seeddesk_wait::Changes::of(root).unwrap()),
                monitor: None,
            }
        }

        fn monitor(monitor: &PowerMonitor) -> Self {
            Self {
                fixture: None,
                monitor: None,
            }
            .and(monitor)
        }

        fn and(mut self, monitor: &PowerMonitor) -> Self {
            self.monitor = Some(monitor.publications());
            self
        }

        #[track_caller]
        fn wait(&self, mut predicate: impl FnMut() -> bool) {
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
            let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
            let mut announcers = Vec::new();
            if let Some(fixture) = &self.fixture {
                announcers.push((fixture.as_fd(), seeddesk_wait::Interest::Readable));
            }
            if let Some(monitor) = &self.monitor {
                announcers.push((monitor.as_fd(), seeddesk_wait::Interest::Readable));
            }
            while !predicate() {
                if seeddesk_wait::first_ready(&announcers, &bound)
                    .unwrap()
                    .is_none()
                {
                    assert!(
                        predicate(),
                        "power fixture did not reach its expected state"
                    );
                    return;
                }
                if let Some(fixture) = &self.fixture {
                    fixture.forget().unwrap();
                }
                if let Some(monitor) = &self.monitor {
                    monitor.clear().unwrap();
                }
            }
        }
    }

    fn fixture_state(root: &Path) -> serde_json::Value {
        fs::read(root.join("state.json"))
            .ok()
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default()
    }

    fn fixture_has(root: &Path, name: &str, mode: &str) -> bool {
        fixture_state(root)["events"]
            .as_array()
            .is_some_and(|events| {
                events
                    .iter()
                    .any(|e| e["event"] == name && e["mode"] == mode)
            })
    }

    #[test]
    fn monitor_admission_reserves_results_and_rolls_back_a_full_command_queue() {
        let mut monitor = PowerMonitor::inert();
        let (commands, queued) = mpsc::sync_channel(8);
        monitor.commands = commands;
        let operation = |request| PowerOperation::Sleep {
            request,
            mode: SleepMode::Hibernate,
        };
        assert!(!monitor.submit(operation(0)));
        for request in 1..=8 {
            assert!(monitor.submit(operation(request)));
        }
        assert!(!monitor.submit(operation(1)));
        assert!(!monitor.submit(operation(9)));
        let first = queued.try_recv().unwrap();
        let second = queued.try_recv().unwrap();
        // The failed send of request 9 returned its reservation.
        assert!(monitor.submit(operation(9)));
        let mut state = monitor.observation.lock().unwrap();
        record_result(
            &mut state,
            &monitor.results,
            &monitor.published,
            &first.operation,
            PowerOutcome::Accepted,
        );
        record_result(
            &mut state,
            &monitor.results,
            &monitor.published,
            &second.operation,
            PowerOutcome::Inhibited,
        );
        assert_eq!(
            state.last_result,
            Some(PowerResult {
                request: 2,
                outcome: PowerOutcome::Inhibited
            })
        );
        drop(state);
        assert!(
            !monitor.submit(operation(1)),
            "completion must survive until delivery"
        );
        assert_eq!(
            monitor.take_results(),
            vec![
                PowerResult {
                    request: 1,
                    outcome: PowerOutcome::Accepted
                },
                PowerResult {
                    request: 2,
                    outcome: PowerOutcome::Inhibited
                },
            ]
        );
        assert!(monitor.take_results().is_empty());
        assert!(monitor.submit(operation(1)));
        assert_eq!(monitor.snapshot().last_result.unwrap().request, 2);
    }

    #[test]
    fn charge_requests_capture_the_active_period_and_refuse_inactive_admission() {
        let mut monitor = PowerMonitor::inert();
        let (commands, queued) = mpsc::sync_channel(8);
        monitor.commands = commands;
        let operation = |request| PowerOperation::ChargeThreshold {
            request,
            device: "charge:fixture".into(),
            enabled: true,
        };
        assert!(!monitor.submit(operation(0)));
        assert!(monitor.submit(operation(1)));
        assert!(queued.try_recv().is_err());
        assert_eq!(
            monitor.take_results(),
            vec![PowerResult {
                request: 1,
                outcome: PowerOutcome::Unavailable,
            }]
        );
        monitor.set_active(true);
        assert!(monitor.submit(operation(2)));
        let command = queued.try_recv().unwrap();
        assert_eq!(command.operation, operation(2));
        assert_eq!(
            command.charge_epoch,
            monitor.desired.charge_admission(false).epoch
        );
        monitor.set_active(false);
        monitor.set_active(true);
        assert_ne!(
            command.charge_epoch,
            monitor.desired.charge_admission(false).epoch
        );
        assert!(!monitor.desired.charge_admission(true).active);
    }

    #[test]
    fn a_reconnect_completes_pending_sleep_without_erasing_other_results_or_releasing_protection() {
        let results = PowerResults::default();
        for request in [41, 42, 43] {
            assert!(results.reserve(request));
        }
        let published = seeddesk_wait::Signal::new();
        let shared = Mutex::new(PowerState {
            preparing: true,
            sleep_epoch: 7,
            sleep_delay: true,
            ..PowerState::default()
        });
        record_result(
            &mut shared.lock().unwrap(),
            &results,
            &published,
            &PowerOperation::Brightness {
                request: 41,
                device: "panel".into(),
                percent: 50,
            },
            PowerOutcome::Accepted,
        );
        let (descriptor, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut connection = PowerConnection {
            delay: Some(HeldInhibitor {
                _fd: descriptor.into(),
                pid: 71,
            }),
            sleep_requests: BTreeSet::from([42, 43]),
            ..PowerConnection::default()
        };
        connection.interrupt_sleep(&results, &shared, &published);
        connection.interrupt_sleep(&results, &shared, &published);
        assert!(connection.sleep_requests.is_empty());
        assert!(
            connection.delay.is_some(),
            "the broker still owes screen protection"
        );
        let state = shared.lock().unwrap();
        assert!(state.preparing && state.sleep_delay);
        assert_eq!(state.sleep_epoch, 7);
        assert_eq!(state.last_result.unwrap().request, 43);
        assert_eq!(
            results.drain(),
            vec![
                PowerResult {
                    request: 41,
                    outcome: PowerOutcome::Accepted
                },
                PowerResult {
                    request: 42,
                    outcome: PowerOutcome::Failed
                },
                PowerResult {
                    request: 43,
                    outcome: PowerOutcome::Failed
                },
            ]
        );
    }

    #[test]
    fn a_helper_start_failure_keeps_battery_lid_and_suspend_observations() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let _clock = crate::clock::harness::HarnessClock::install(root);
        let bus_path = root.join("bus");
        let announced = Announced::fixture(root);
        let mut children = Children(vec![Command::new("dbus-daemon")
            .args(["--session", "--nofork"])
            .arg(format!("--address=unix:path={}", bus_path.display()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap()]);
        announced.wait(|| Connection::wait_until_listening(&bus_path));
        children.0.push(
            Command::new("/usr/bin/python3")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vm/power_service_fixture.py"),
                )
                .arg(root)
                .arg("helper-unavailable")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        announced.wait(|| root.join("state.json").exists());
        let monitor = PowerMonitor::start_with(
            Desired::default(),
            bus_path,
            root.join("backlights"),
            BusIdentity::Unavailable,
        );
        monitor.desired.set_active(true);
        monitor.desired.set_claim_lid(true);
        monitor.desired.set_sleep_inhibited(true);
        monitor.desired.set_idle_inhibited(true);
        let announced = announced.and(&monitor);
        announced.wait(|| {
            let state = monitor.snapshot();
            state.connected
                && state.battery_percent.is_some()
                && state.lid_closed.is_some()
                && state.on_battery.is_some()
                && state.suspend_available
                && state.missing_inhibitors.len() == 5
        });
        let before = monitor.snapshot();
        assert_eq!(
            before.missing_inhibitors,
            vec![
                PowerInhibitor::SleepDelay,
                PowerInhibitor::Lid,
                PowerInhibitor::Sleep,
                PowerInhibitor::Idle,
                PowerInhibitor::PowerKey
            ]
        );
        assert!(!before.sleep_delay);
        assert!(!before.lid_owned);
        assert_eq!(before.sleep_epoch, 0);
        assert!(!SESSION_PROTECTION.is_pending());
        assert!(monitor.submit(PowerOperation::Suspend { request: 71 }));
        announced.wait(|| monitor.snapshot().last_result.is_some());
        let after = monitor.snapshot();
        assert_eq!(
            after.last_result,
            Some(PowerResult {
                request: 71,
                outcome: PowerOutcome::Unavailable
            })
        );
        assert!(after.connected);
        assert_eq!(after.battery_percent, before.battery_percent);
        assert_eq!(after.lid_closed, before.lid_closed);
    }

    #[test]
    fn listed_inhibitors_exclude_current_and_retired_helpers_but_not_other_programs() {
        const OWN: u32 = 1000;
        const OTHER: u32 = 1001;
        let inventory = |rows: &[(u32, u32, &str, &str)]| {
            Message::reply_to(
                &manager("ListInhibitors"),
                vec![Value::Array {
                    element: "(ssssuu)".into(),
                    items: rows
                        .iter()
                        .map(|(uid, pid, what, mode)| {
                            Value::Struct(vec![
                                Value::Str((*what).into()),
                                Value::Str("fixture".into()),
                                Value::Str("fixture".into()),
                                Value::Str((*mode).into()),
                                Value::Uint32(*uid),
                                Value::Uint32(*pid),
                            ])
                        })
                        .collect(),
                }],
            )
        };
        let ours = inventory(&[
            (
                OWN,
                71,
                "handle-lid-switch:sleep:idle:handle-power-key",
                "block",
            ),
            (OWN, 72, "sleep:idle", "block-weak"),
        ]);
        assert_eq!(
            read_inhibitors(&ours, &[71, 72], OWN).unwrap(),
            (false, false, false, false)
        );
        assert_eq!(
            read_inhibitors(&ours, &[72], OWN).unwrap(),
            (true, true, true, true)
        );
        for (uid, what, expected) in [
            (OWN, "handle-lid-switch", (true, false, false, false)),
            (OWN, "sleep", (false, true, false, false)),
            (OWN, "idle", (false, false, true, false)),
            (OWN, "handle-power-key", (false, false, false, true)),
            // Another account's lid, sleep and power-key blockers count; its
            // idle blocker has no say over this session's automatic lock.
            (OTHER, "handle-lid-switch", (true, false, false, false)),
            (OTHER, "sleep", (false, true, false, false)),
            (OTHER, "idle", (false, false, false, false)),
            (OTHER, "handle-power-key", (false, false, false, true)),
        ] {
            let inventory = inventory(&[
                (OWN, 71, "handle-lid-switch:sleep:idle", "block"),
                (uid, 99, what, "block"),
            ]);
            assert_eq!(
                read_inhibitors(&inventory, &[71, 72], OWN).unwrap(),
                expected
            );
        }
        assert_eq!(
            read_inhibitors(&inventory(&[(OWN, 99, "sleep", "delay")]), &[], OWN).unwrap(),
            (false, false, false, false)
        );
        let crowded = (0..5_000)
            .map(|pid| (OTHER, pid, "sleep", "delay"))
            .collect::<Vec<_>>();
        assert_eq!(
            read_inhibitors(&inventory(&crowded), &[], OWN).unwrap(),
            (false, false, false, false)
        );
    }

    #[test]
    fn losing_the_acquisition_client_retains_held_descriptors_and_retries_only_when_needed() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        let (descriptor, mut other) = std::os::unix::net::UnixStream::pair().unwrap();
        let held = HeldInhibitor {
            _fd: descriptor.into(),
            pid: 71,
        };
        let mut client = InhibitorClient::default();
        client.pending.insert(1, Pending::new(Query::Delay));
        client.unavailable(&"helper died");
        assert!(client.pending.is_empty());
        other.write_all(b"still held").unwrap();
        let mut retained = std::os::unix::net::UnixStream::from(held._fd.try_clone().unwrap());
        let mut bytes = [0; 10];
        std::io::Read::read_exact(&mut retained, &mut bytes).unwrap();
        assert_eq!(&bytes, b"still held");
        client.send_with(Query::Lid, inhibit("handle-lid-switch", "block"), || {
            panic!("retried before its bound")
        });
        clock.advance(RECONNECT_RETRY);
        let mut opened = false;
        client.send_with(Query::Lid, inhibit("handle-lid-switch", "block"), || {
            opened = true;
            bail!("could not start helper")
        });
        assert!(opened);
        assert_eq!(held.pid, 71);
        assert!(client.user.is_none());
        assert!(client.pending.is_empty());
    }

    #[test]
    fn refusal_is_recorded_once_until_that_inhibitor_is_acquired() {
        let mut client = InhibitorClient::default();
        client.refused(PowerInhibitor::Sleep, &"denied");
        client.refused(PowerInhibitor::Sleep, &"denied again");
        client.refused(PowerInhibitor::Idle, &"denied");
        assert_eq!(client.refused.len(), 2);
        let reply = Message::reply_to(&manager("Inhibit"), vec![]);
        assert!(client.held(PowerInhibitor::Sleep, &reply).is_none());
        assert!(client.refused.contains(&PowerInhibitor::Sleep));
    }

    #[test]
    fn an_unreadable_or_foreign_inhibitor_list_costs_only_that_reading() {
        seeddesk_test_seal::seal_test!();
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let clock = crate::clock::harness::HarnessClock::install(root);
        let allocation = root.file_name().unwrap().to_str().unwrap();
        let bus_path = root.join("bus");
        let announced = Announced::fixture(root);
        let mut children = Children(vec![Command::new("dbus-daemon")
            .args(["--session", "--nofork"])
            .arg(format!("--address=unix:path={}", bus_path.display()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap()]);
        announced.wait(|| Connection::wait_until_listening(&bus_path));
        children.0.push(
            Command::new("/usr/bin/python3")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vm/power_service_fixture.py"),
                )
                .arg(root)
                .arg(allocation)
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        announced.wait(|| root.join("state.json").exists());
        let monitor = PowerMonitor::start_at(bus_path, root.join("backlights"));
        let announced = announced.and(&monitor);
        let mut ordinal = 0_u64;
        // Each acknowledged command is followed by a whole reading interval
        // on the test's clock, so the reading that follows is asked for after
        // the fixture took the command, whenever the monitor gets to it.
        let mut control = |mut values: serde_json::Value| {
            ordinal += 1;
            values["allocation"] = serde_json::json!(allocation);
            values["ordinal"] = serde_json::json!(ordinal);
            seeddesk_atomic_file::write(
                root.join("control.new"),
                serde_json::to_vec(&values).unwrap(),
            )
            .unwrap();
            fs::rename(root.join("control.new"), root.join("control.json")).unwrap();
            announced.wait(|| fixture_state(root)["command"] == ordinal);
            clock.advance(POLL);
        };
        struct FailureState<'a>(&'a PowerMonitor, &'a Path);
        impl Drop for FailureState<'_> {
            fn drop(&mut self) {
                if thread::panicking() {
                    eprintln!(
                        "power fixture snapshot: {:?}\npower fixture state: {}",
                        self.0.snapshot(),
                        fixture_state(self.1)
                    );
                }
            }
        }
        let _failure_state = FailureState(&monitor, root);
        let own_idle = serde_json::json!({"inhibitors": ["idle"]});
        monitor.desired.set_active(true);
        monitor.desired.set_claim_lid(true);
        control(own_idle.clone());
        announced.wait(|| {
            let state = monitor.snapshot();
            state.connected && state.sleep_delay && state.lid_owned && state.idle_inhibited
        });
        let held = |what: &str, mode: &str| {
            fixture_state(root)["held"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|held| held["what"] == what && held["mode"] == mode)
                .map(|held| held["serial"].as_u64().unwrap())
                .collect::<Vec<_>>()
        };
        let (delay, lid) = (held("sleep", "delay"), held("handle-lid-switch", "block"));
        assert_eq!((delay.len(), lid.len()), (1, 1));
        let epoch = monitor.snapshot().sleep_epoch;
        let caller = fixture_state(root)["inventory"]["caller"].clone();
        assert!(caller.is_string());
        let kept = |case: &str| {
            let state = monitor.snapshot();
            assert!(
                state.connected && state.sleep_delay && state.lid_owned && !state.idle_inhibited,
                "{case}"
            );
            assert_eq!(state.sleep_epoch, epoch, "{case}");
            assert!(
                !fixture_state(root)["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["event"] == "released"
                        && (e["serial"] == delay[0] || e["serial"] == lid[0])),
                "{case}"
            );
        };
        let other_uid = unsafe { libc::geteuid() }.wrapping_add(1);
        for (case, values) in [
            (
                "another account's idle row",
                serde_json::json!({"inhibitors": ["idle"], "inhibitor_uid": other_uid}),
            ),
            (
                "an error reply",
                serde_json::json!({"inhibitors": ["idle"], "inhibitors_error": true}),
            ),
            (
                "a list over the size limit",
                serde_json::json!({"inhibitors": ["idle"], "inhibitor_reason_bytes": 9 << 20}),
            ),
        ] {
            control(values);
            // Only a reading that took the case clears idle.
            announced.wait(|| !monitor.snapshot().idle_inhibited);
            kept(case);
            control(own_idle.clone());
            announced.wait(|| monitor.snapshot().idle_inhibited);
            assert_eq!(fixture_state(root)["inventory"]["caller"], caller, "{case}");
        }
        // The battery reading follows the signal on the same connection.
        control(serde_json::json!({
            "inhibitors": [],
            "addressed_signal_bytes": 9 << 20,
            "percentage": 74.0,
        }));
        announced.wait(|| {
            let state = monitor.snapshot();
            state.battery_percent == Some(74) && !state.idle_inhibited
        });
        kept("an addressed signal over the size limit");
        control(own_idle);
        announced.wait(|| monitor.snapshot().idle_inhibited);
        assert_eq!(fixture_state(root)["inventory"]["caller"], caller);
    }

    #[test]
    fn power_services_hold_real_delay_descriptors_and_ignore_repeated_or_stale_preparation() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let allocation = root.file_name().unwrap().to_str().unwrap();
        let bus_path = root.join("bus");
        let announced = Announced::fixture(root);
        let mut children = Children(vec![Command::new("dbus-daemon")
            .args(["--session", "--nofork"])
            .arg(format!("--address=unix:path={}", bus_path.display()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap()]);
        announced.wait(|| Connection::wait_until_listening(&bus_path));
        children.0.push(
            Command::new("/usr/bin/python3")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vm/power_service_fixture.py"),
                )
                .arg(root)
                .arg(allocation)
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        announced.wait(|| root.join("state.json").exists());
        assert_eq!(fixture_state(root)["allocation"], allocation);
        let monitor = PowerMonitor::start_at(bus_path, root.join("backlights"));
        let announced = announced.and(&monitor);
        let mut ordinal = 0_u64;
        let mut control = |mut values: serde_json::Value| {
            ordinal += 1;
            values["allocation"] = serde_json::json!(allocation);
            values["ordinal"] = serde_json::json!(ordinal);
            seeddesk_atomic_file::write(
                root.join("control.new"),
                serde_json::to_vec(&values).unwrap(),
            )
            .unwrap();
            fs::rename(root.join("control.new"), root.join("control.json")).unwrap();
            announced.wait(|| fixture_state(root)["command"] == ordinal);
        };
        struct FailureState<'a>(&'a PowerMonitor, &'a Path);
        impl Drop for FailureState<'_> {
            fn drop(&mut self) {
                if thread::panicking() {
                    eprintln!(
                        "power fixture snapshot: {:?}\npower fixture events: {}",
                        self.0.snapshot(),
                        fixture_state(self.1)
                    );
                }
            }
        }
        let _failure_state = FailureState(&monitor, root);
        monitor.desired.set_active(true);
        announced.wait(|| monitor.snapshot().sleep_delay && monitor.snapshot().suspend_available);
        let initial_delay = fixture_state(root)["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["event"] == "inhibit" && e["what"] == "sleep" && e["mode"] == "delay")
            .map(|e| e["serial"].as_u64().unwrap())
            .max()
            .unwrap();
        let initial_delay_released = || {
            fixture_state(root)["events"]
                .as_array()
                .is_some_and(|events| {
                    events
                        .iter()
                        .any(|e| e["event"] == "released" && e["serial"] == initial_delay)
                })
        };
        control(serde_json::json!({"command": "prepare-external"}));
        announced.wait(|| monitor.snapshot().preparing);
        assert!(
            !SESSION_PROTECTION.is_pending(),
            "a monitor the harness did not start raised the process-wide session protection in a \
             test build, where every unit test of the process shares it"
        );
        let epoch = monitor.snapshot().sleep_epoch;
        assert!(epoch > 0);
        // The look that published the preparation also decided what became
        // of the delay, before the broker protected anything.
        assert!(
            monitor.snapshot().sleep_delay && !initial_delay_released(),
            "sleep ran before the broker secured the screen"
        );
        monitor.desired.prepare(epoch + 1);
        // Repeats prepare-external before a battery reply sent after it on the same connection:
        // observing battery=74 proves the monitor also processed the repeat and wrong epoch.
        control(serde_json::json!({"command": "prepare-external", "percentage": 74.0}));
        announced.wait(|| monitor.snapshot().battery_percent == Some(74));
        let state = monitor.snapshot();
        assert!(
            state.sleep_delay && !initial_delay_released(),
            "wrong epoch released the sleep delay"
        );
        assert_eq!(state.sleep_epoch, epoch);
        monitor.desired.prepare(epoch);
        announced.wait(initial_delay_released);
        control(serde_json::json!({"command": "resume-external"}));
        announced.wait(|| monitor.snapshot().resume_serial == 1 && monitor.snapshot().sleep_delay);
        assert!(!monitor.snapshot().preparing);
        control(
            serde_json::json!({"refuse_suspend": true, "inhibitors": ["handle-lid-switch", "idle"]}),
        );
        monitor.desired.set_claim_lid(true);
        announced.wait(|| {
            monitor.snapshot().other_lid_owner
                && monitor.snapshot().idle_inhibited
                && !monitor.snapshot().lid_owned
        });
        assert!(!monitor.snapshot().sleep_inhibited);
        assert!(monitor.submit(PowerOperation::Suspend { request: 9 }));
        announced.wait(|| {
            monitor
                .snapshot()
                .last_result
                .is_some_and(|r| r.request == 9)
        });
        assert_eq!(
            monitor.snapshot().last_result.unwrap().outcome,
            PowerOutcome::Inhibited
        );
        assert!(fixture_state(root)["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["event"] == "suspend" && e["flags"] == 1));
        monitor.desired.set_sleep_inhibited(true);
        announced.wait(|| fixture_has(root, "inhibit", "block"));
        assert!(monitor.submit(PowerOperation::Suspend { request: 10 }));
        announced.wait(|| {
            monitor
                .snapshot()
                .last_result
                .is_some_and(|r| r.request == 10)
        });
        assert_eq!(
            monitor.snapshot().last_result.unwrap().outcome,
            PowerOutcome::Inhibited
        );
        monitor.desired.set_sleep_inhibited(false);
        announced.wait(|| fixture_has(root, "released", "block"));
        monitor.desired.set_idle_inhibited(true);
        announced.wait(|| {
            fixture_state(root)["events"]
                .as_array()
                .is_some_and(|events| {
                    events.iter().any(|e| {
                        e["event"] == "inhibit" && e["what"] == "idle" && e["mode"] == "block"
                    })
                })
        });
        monitor.desired.set_idle_inhibited(false);
        announced.wait(|| {
            fixture_state(root)["events"]
                .as_array()
                .is_some_and(|events| {
                    events.iter().any(|e| {
                        e["event"] == "released" && e["what"] == "idle" && e["mode"] == "block"
                    })
                })
        });
        let delay_serial = fixture_state(root)["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["event"] == "inhibit" && e["what"] == "sleep" && e["mode"] == "delay")
            .map(|e| e["serial"].as_u64().unwrap())
            .max()
            .unwrap();
        let before_restart = monitor.snapshot().sleep_epoch;
        control(serde_json::json!({"command": "restart-login"}));
        announced.wait(|| {
            !monitor.snapshot().connected && monitor.snapshot().sleep_epoch > before_restart
        });
        let released_delay = || {
            fixture_state(root)["events"]
                .as_array()
                .is_some_and(|events| {
                    events
                        .iter()
                        .any(|e| e["event"] == "released" && e["serial"] == delay_serial)
                })
        };
        // The fixture looks at every descriptor it handed out before it
        // acknowledges a command, so this acknowledgement says whether the
        // delay ended before the monitor said it lost the services.
        control(serde_json::json!({}));
        assert!(
            !released_delay(),
            "a service-owner change discarded the delay before protection"
        );
        monitor.desired.prepare(monitor.snapshot().sleep_epoch);
        announced.wait(released_delay);
        announced.wait(|| monitor.snapshot().connected && monitor.snapshot().sleep_delay);
        control(serde_json::json!({"on_battery": false, "percentage": 19.0, "warning": 3}));
        announced.wait(|| {
            let state = monitor.snapshot();
            state.lid_owned
                && state.on_battery == Some(false)
                && state.battery_percent == Some(19)
                && state.charging
                && state.battery_warning == 3
        });
        monitor.desired.set_active(false);
        announced.wait(|| !monitor.snapshot().lid_owned);
        announced.wait(|| {
            fixture_state(root)["events"]
                .as_array()
                .is_some_and(|events| {
                    events
                        .iter()
                        .any(|e| e["event"] == "released" && e["what"] == "handle-lid-switch")
                })
        });
        monitor.desired.set_active(true);
        announced.wait(|| monitor.snapshot().lid_owned);
        control(serde_json::json!({"inhibitors": ["handle-lid-switch"]}));
        announced.wait(|| monitor.snapshot().other_lid_owner && !monitor.snapshot().lid_owned);
        control(serde_json::json!({"defer_suspend_reply": true}));
        announced.wait(|| !monitor.snapshot().other_lid_owner);
        assert!(monitor.submit(PowerOperation::Suspend { request: 11 }));
        announced.wait(|| monitor.snapshot().preparing);
        monitor.desired.prepare(monitor.snapshot().sleep_epoch);
        // That the preparation keeps the sleep call alive past its timeout is
        // `a_sleep_preparation_renews_only_the_sleep_call`.
        assert!(
            monitor.snapshot().connected,
            "a responsive host's sleep preparation is progress, not a transport timeout"
        );
        assert!(!monitor
            .snapshot()
            .last_result
            .is_some_and(|r| r.request == 11));
        control(serde_json::json!({"command": "resume-external", "fail_deferred_suspend": true}));
        announced.wait(|| {
            monitor
                .snapshot()
                .last_result
                .is_some_and(|r| r.request == 11)
        });
        assert_eq!(
            monitor.snapshot().last_result.unwrap().outcome,
            PowerOutcome::Failed
        );
        monitor.desired.stop();
    }

    /// Proves sleep preparation renews only the sleep call while ordinary queries still time out,
    /// using already-passed deadlines rather than waiting out the call timeout.
    #[test]
    fn a_sleep_preparation_renews_only_the_sleep_call() {
        let passed = POWER_SERVICE_CALL.now();
        let call = |query| Pending {
            deadline: passed,
            ..Pending::new(query)
        };
        let sleep = || Query::Suspend(PowerOperation::Suspend { request: 1 });
        let mut preparing = BTreeMap::from([(1, call(sleep()))]);
        assert_eq!(
            take_overdue(&mut preparing, true),
            Overdue::default(),
            "a sleep preparation is progress on the sleep call"
        );
        assert!(preparing[&1].deadline > passed);
        let mut waiting = BTreeMap::from([(1, call(sleep()))]);
        assert_eq!(
            take_overdue(&mut waiting, false).other,
            Some("sleep"),
            "a sleep call nothing has prepared for still times out"
        );
        let mut silent = BTreeMap::from([(1, call(sleep())), (2, call(Query::Inhibitors))]);
        assert_eq!(
            take_overdue(&mut silent, true).other,
            Some("list_inhibitors"),
            "a preparation does not excuse an unanswered query"
        );
    }

    /// Only the questions that wait behind polkit may stay unanswered, whatever else is open, and
    /// each is dealt with once while its late answer still finds it.
    #[test]
    fn only_a_sleep_question_may_stay_unanswered() {
        let passed = POWER_SERVICE_CALL.now();
        let call = |query| Pending {
            deadline: passed,
            ..Pending::new(query)
        };
        let mut questions = SLEEP_MODES
            .into_iter()
            .zip(1..)
            .map(|(mode, serial)| (serial, call(Query::Capability(mode))))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            take_overdue(&mut questions, false),
            Overdue {
                capabilities: SLEEP_MODES.to_vec(),
                other: None,
            }
        );
        assert_eq!(take_overdue(&mut questions, false), Overdue::default());
        assert_eq!(questions.len(), 3, "a late answer finds its question");
        for query in [
            Query::Manager,
            Query::ActivatePower,
            Query::PowerOwner,
            Query::Battery,
            Query::Supply,
            Query::Critical,
            Query::Interface,
            Query::Inhibitors,
            Query::Session,
            Query::LockedHint,
            Query::Sessions,
            Query::LockOther("c2".into()),
        ] {
            let name = query.name();
            let mut pending = BTreeMap::from([
                (1, call(Query::Capability(SleepMode::Suspend))),
                (2, call(query)),
            ]);
            assert_eq!(
                take_overdue(&mut pending, false),
                Overdue {
                    capabilities: vec![SleepMode::Suspend],
                    other: Some(name),
                }
            );
        }
    }

    /// A round follows only what can change an answer, and an answer that was not withheld is not
    /// asked for again.
    #[test]
    fn sleep_questions_are_asked_again_only_for_a_reason() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        let mut questions = SleepQuestions::new(0);
        assert!(questions.take_due(false), "a new connection asks");
        assert!(questions.answer(SleepMode::Suspend, Some("yes")));
        assert!(!questions.answer(SleepMode::Hibernate, Some("na")));
        questions.follow_active(true);
        questions.follow_blockers(true);
        questions.follow_blockers(false);
        clock.advance(CAPABILITY_RETRY * 10);
        assert!(!questions.take_due(false), "nothing was withheld");

        questions.follow_blockers(true);
        assert!(!questions.answer(SleepMode::Suspend, Some("challenge")));
        assert!(!questions.take_due(false), "the blocker still stands");
        questions.follow_blockers(false);
        assert!(
            !questions.take_due(true),
            "a question under way decides first"
        );
        assert!(questions.take_due(false), "the blocker is gone");
        assert!(!questions.take_due(false), "once");
        questions.follow_active(false);
        questions.follow_active(true);
        assert!(
            questions.take_due(false),
            "this login is the active one again"
        );

        questions.failed(SleepMode::Suspend);
        assert!(!questions.take_due(false));
        clock.advance(CAPABILITY_RETRY);
        assert!(questions.take_due(false), "a failed question is repeated");
        assert!(questions.answer(SleepMode::Suspend, Some("yes")));
        clock.advance(CAPABILITY_RETRY);
        assert!(!questions.take_due(false));
    }

    /// Services that fail while the machine was going to sleep are the sleep's, even when the
    /// broker was not handed its announcement yet; the person is told of no disturbance then.
    #[test]
    fn only_services_that_fail_outside_a_sleep_are_a_disturbance() {
        let held = || {
            let (descriptor, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
            Some(HeldInhibitor {
                _fd: descriptor.into(),
                pid: 71,
            })
        };
        let awake = PowerState {
            sleep_epoch: 4,
            ..PowerState::default()
        };
        let connection = |delay, epoch| PowerConnection {
            delay,
            epoch,
            ..PowerConnection::default()
        };
        assert_eq!(
            connection(None, 4).disturbed(&awake),
            None,
            "nothing is lost with no delay held"
        );
        assert_eq!(connection(held(), 4).disturbed(&awake), Some((5, true)));
        let asleep = PowerState {
            preparing: true,
            ..awake.clone()
        };
        assert_eq!(connection(held(), 4).disturbed(&asleep), Some((5, false)));
        assert_eq!(connection(held(), 5).disturbed(&awake), Some((6, false)));
    }

    /// In test builds where one process runs many unit tests, only a harnessed monitor (running
    /// alone in a sealed copy of the test binary) raises process-wide SESSION_PROTECTION.
    #[test]
    fn only_a_harnessed_monitor_raises_session_protection_in_a_test_build() {
        assert!(!Desired::default().raises_session_protection());
        assert!(Desired {
            harnessed: true,
            ..Desired::default()
        }
        .raises_session_protection());
    }

    #[test]
    fn power_capability_requires_the_inhibitor_respecting_method() {
        assert!(supports_inhibited_sleep("<node><interface name='org.freedesktop.login1.Manager'><method name='SuspendWithFlags'><arg type='t' direction='in'/></method></interface></node>", SleepMode::Suspend));
        assert!(supports_inhibited_sleep(
            "<method name=\"SuspendWithFlags\">",
            SleepMode::Suspend
        ));
        assert!(!supports_inhibited_sleep(
            "<method name='Suspend'>",
            SleepMode::Suspend
        ));
        assert!(!supports_inhibited_sleep(
            "<property name='SuspendWithFlags'>",
            SleepMode::Suspend
        ));
        assert!(!supports_inhibited_sleep(
            &"x".repeat(128 * 1024 + 1),
            SleepMode::Suspend
        ));
        for mode in SLEEP_MODES {
            let (capability, action) = sleep_methods(mode);
            assert!(supports_inhibited_sleep(
                &format!("<method name='{action}'>"),
                mode
            ));
            assert!(!supports_inhibited_sleep(
                &format!("<method name='{capability}'>"),
                mode
            ));
            for other in SLEEP_MODES.into_iter().filter(|other| *other != mode) {
                assert!(!supports_inhibited_sleep(
                    &format!("<method name='{action}'>"),
                    other
                ));
            }
        }
    }

    #[test]
    fn sleep_modes_require_their_own_capability_and_the_same_protected_resources() {
        let mut capabilities = SleepCapabilities::default();
        let mut flags = SleepCapabilities::default();
        let mut state = PowerState {
            session_active: true,
            sleep_delay: true,
            ..PowerState::default()
        };
        for mode in SLEEP_MODES {
            capabilities.set(mode, true);
            capabilities.publish(&flags, &mut state);
            assert!(
                !state.can_sleep(mode),
                "capability alone permits an unsafe action"
            );
            flags.set(mode, true);
            capabilities.publish(&flags, &mut state);
            assert!(state.can_sleep(mode));
            assert_eq!(sleep_refusal(&state, mode, true, false, false), None);
            let operation = PowerOperation::Sleep { request: 17, mode };
            assert_eq!(
                result(&operation, PowerOutcome::Accepted),
                Some(PowerResult {
                    request: 17,
                    outcome: PowerOutcome::Accepted,
                })
            );
            for (changed, known, inhibited, pending, expected) in [
                (
                    PowerState {
                        session_active: false,
                        ..state.clone()
                    },
                    true,
                    false,
                    false,
                    PowerOutcome::Unavailable,
                ),
                (
                    PowerState {
                        sleep_delay: false,
                        ..state.clone()
                    },
                    true,
                    false,
                    false,
                    PowerOutcome::Unavailable,
                ),
                (
                    state.clone(),
                    false,
                    false,
                    false,
                    PowerOutcome::Unavailable,
                ),
                (state.clone(), true, true, false, PowerOutcome::Inhibited),
                (
                    PowerState {
                        sleep_inhibited: true,
                        ..state.clone()
                    },
                    true,
                    false,
                    false,
                    PowerOutcome::Inhibited,
                ),
                (
                    PowerState {
                        preparing: true,
                        ..state.clone()
                    },
                    true,
                    false,
                    false,
                    PowerOutcome::Busy,
                ),
                (state.clone(), true, false, true, PowerOutcome::Busy),
            ] {
                assert_eq!(
                    sleep_refusal(&changed, mode, known, inhibited, pending),
                    Some(expected)
                );
            }
            capabilities.set(mode, false);
            capabilities.publish(&flags, &mut state);
            assert_eq!(
                sleep_refusal(&state, mode, true, false, false),
                Some(PowerOutcome::Unavailable)
            );
        }
        assert_eq!(
            result(
                &PowerOperation::Suspend { request: 18 },
                PowerOutcome::Accepted
            ),
            Some(PowerResult {
                request: 18,
                outcome: PowerOutcome::Accepted,
            })
        );
    }

    #[test]
    fn only_a_session_object_logind_could_keep_is_followed_for_the_login() {
        // The path goes into a match rule as written, so nothing that could
        // end the rule's quoting, or name another object, is taken.
        assert!(valid_login_object("/org/freedesktop/login1/session/c1"));
        assert!(valid_login_object("/org/freedesktop/login1/session/_32"));
        for refused in [
            "/org/freedesktop/login1/session/",
            "/org/freedesktop/login1/session/c1/x",
            "/org/freedesktop/login1/session/c1',path='/",
            "/org/freedesktop/login1/user/_1000",
            "/org/freedesktop/login1",
        ] {
            assert!(!valid_login_object(refused), "{refused}");
        }
    }

    #[test]
    fn power_replies_require_the_expected_service_owner_and_message_kind() {
        let mut reply = Message::reply_to(&manager("CanSuspend"), vec![Value::Str("yes".into())]);
        reply.sender = Some(":1.42".into());
        assert!(!trusted_power_reply(&reply, Some(":1.41")));
        assert!(!trusted_power_reply(&reply, None));
        assert!(trusted_power_reply(&reply, Some(":1.42")));
        reply.kind = MessageKind::Signal;
        assert!(!trusted_power_reply(&reply, Some(":1.42")));
        reply.kind = MessageKind::Error;
        reply.sender = Some(BUS_SERVICE.into());
        assert!(trusted_power_reply(&reply, Some(":1.42")));
    }

    #[test]
    fn backlight_requests_are_unavailable_without_logind_and_readings_still_refresh() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let panel = root.join("panel");
        fs::create_dir(&panel).unwrap();
        for (name, value) in [
            ("type", "raw"),
            ("max_brightness", "1000"),
            ("brightness", "500"),
        ] {
            seeddesk_atomic_file::write(panel.join(name), value).unwrap();
        }
        let monitor = PowerMonitor::start_at(root.join("absent-bus"), root.to_owned());
        monitor.desired.set_active(true);
        let announced = Announced::monitor(&monitor);
        announced.wait(|| !monitor.snapshot().backlights.is_empty());
        let light = monitor.snapshot().backlights[0].clone();
        assert!(monitor.submit(PowerOperation::Brightness {
            request: 1,
            device: light.id,
            percent: 55,
        }));
        announced.wait(|| {
            monitor
                .snapshot()
                .last_result
                .is_some_and(|result| result.request == 1)
        });
        let state = monitor.snapshot();
        assert!(!state.connected);
        assert_eq!(
            state.last_result.unwrap().outcome,
            PowerOutcome::Unavailable
        );
        assert_eq!(state.backlights[0].percent, 50);
        assert_eq!(fs::read_to_string(panel.join("brightness")).unwrap(), "500");
    }

    #[test]
    fn backlight_targets_revalidate_identity_and_bound_brightness() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let panel = root.join("panel");
        fs::create_dir(&panel).unwrap();
        for (name, value) in [
            ("type", "raw"),
            ("max_brightness", "1000"),
            ("brightness", "500"),
        ] {
            seeddesk_atomic_file::write(panel.join(name), value).unwrap();
        }
        let id = read_backlights(root)[0].id.clone();
        assert_eq!(brightness_target(root, &id, 25), Ok(("panel".into(), 250)));
        assert_eq!(brightness_target(root, &id, 1), Ok(("panel".into(), 10)));
        assert_eq!(brightness_target(root, &id, 0), Err(PowerOutcome::Failed));
        assert_eq!(brightness_target(root, &id, 101), Err(PowerOutcome::Failed));
        fs::rename(&panel, root.join("old")).unwrap();
        fs::create_dir(&panel).unwrap();
        for (name, value) in [
            ("type", "raw"),
            ("max_brightness", "1000"),
            ("brightness", "500"),
        ] {
            seeddesk_atomic_file::write(panel.join(name), value).unwrap();
        }
        assert_eq!(
            brightness_target(root, &id, 25),
            Err(PowerOutcome::DeviceChanged)
        );
        assert_eq!(
            brightness_target(root, "../../bad", 25),
            Err(PowerOutcome::DeviceChanged)
        );
    }

    #[test]
    fn desired_mutations_wake_the_service_immediately() {
        let desired = Desired::default();
        let woken = desired.changed.subscribe().unwrap();
        let assert_woken = |label: &str| {
            assert!(
                seeddesk_wait::ready(
                    &*woken,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Now
                )
                .unwrap(),
                "{label} did not wake the power service"
            );
            woken.clear().unwrap();
        };
        let assert_quiet = |label: &str| {
            assert!(
                !seeddesk_wait::ready(
                    &*woken,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Now
                )
                .unwrap(),
                "{label} spuriously woke the power service"
            );
        };

        assert_quiet("initial");
        desired.set_active(false);
        assert_quiet("unchanged active");
        desired.set_active(true);
        assert_woken("set_active");
        desired.set_claim_lid(true);
        assert_woken("set_claim_lid");
        desired.set_sleep_inhibited(true);
        assert_woken("set_sleep_inhibited");
        desired.set_idle_inhibited(true);
        assert_woken("set_idle_inhibited");
        assert!(!desired.set_locked(true));
        assert_woken("set_locked");
        assert!(desired.set_locked(true));
        assert_quiet("unchanged locked");
        desired.prepare(7);
        assert_woken("prepare");
        desired.stop();
        assert_woken("stop");
    }

    #[test]
    fn login_request_batch_preserves_order_of_lock_and_unlock() {
        let requests = LoginRequests::default();
        assert_eq!(requests.take(), LoginRequestBatch::Empty);

        requests.record_lock();
        assert_eq!(requests.take(), LoginRequestBatch::Lock);
        assert_eq!(requests.take(), LoginRequestBatch::Empty);

        requests.record_unlock();
        assert_eq!(requests.take(), LoginRequestBatch::Unlock);
        assert_eq!(requests.take(), LoginRequestBatch::Empty);

        requests.record_unlock();
        requests.record_lock();
        assert_eq!(requests.take(), LoginRequestBatch::Lock);
        assert_eq!(requests.take(), LoginRequestBatch::Empty);

        requests.record_lock();
        requests.record_unlock();
        assert_eq!(requests.take(), LoginRequestBatch::LockThenUnlock);
        assert_eq!(requests.take(), LoginRequestBatch::Empty);

        requests.record_lock();
        requests.record_unlock();
        requests.record_lock();
        assert_eq!(requests.take(), LoginRequestBatch::Lock);

        requests.record_unlock();
        requests.record_lock();
        requests.record_unlock();
        assert_eq!(requests.take(), LoginRequestBatch::LockThenUnlock);

        requests.record_lock();
        requests.record_lock();
        assert_eq!(requests.take(), LoginRequestBatch::Lock);

        requests.record_unlock();
        requests.record_unlock();
        assert_eq!(requests.take(), LoginRequestBatch::Unlock);
    }
}

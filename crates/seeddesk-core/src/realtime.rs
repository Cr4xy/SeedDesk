//! Non-root realtime scheduling protection for frame-critical threads and
//! explicit demotion for background shader/pipeline compilation workers.
//!
//! Gate workers and Test Worker Pool jobs run inside
//! `seeddesk-background-work.service`, but an always-busy host with 20+ active
//! cores can still delay 144+ Hz frame deadlines if frame-critical threads
//! compete under ordinary `SCHED_OTHER`. This module requests bounded
//! `SCHED_RR | SCHED_RESET_ON_FORK` promotion through `org.freedesktop.RealtimeKit1`
//! after installing `RLIMIT_RTTIME`, falls back cleanly to high-priority nice
//! (`MakeThreadHighPriority` or SeedDesk's privileged priority service) when
//! `rtkit-daemon` is absent or refuses realtime scheduling, and provides
//! explicit demotion back to `SCHED_OTHER` / `nice = +10` for background
//! compilation threads.
//!
//! A runaway realtime thread reaches `RLIMIT_RTTIME`'s soft limit first: the
//! kernel sends `SIGXCPU`, and this module's handler moves every thread it
//! promoted back to `SCHED_OTHER`. The hard limit's `SIGKILL` remains only as
//! the backstop for a failed demotion. A process may then try to restore those
//! threads a fixed number of times; see [`RealtimeRestoration`].

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::{
        atomic::{AtomicI32, AtomicU8, Ordering},
        OnceLock,
    },
    time::{Duration, Instant},
};

#[path = "realtime_restore.rs"]
mod restore;

pub use restore::{
    promote_thread_tid, restore_demoted_threads, RealtimeRestoration, RestorationPlan,
    ThreadRestoration, RESTORATION_ATTEMPTS, RESTORATION_BACKOFF, RESTORATION_DELAY,
};

use crate::{
    dbus::{Connection, Message, MessageKind, Value, PROPERTIES_INTERFACE},
    process_priority::{
        PriorityOutcome, PriorityRequest, HIGHEST_PRIORITY_NICE, PROCESS_PRIORITY_SOCKET_ENV,
    },
    socket_end::EndOnDrop,
};

pub const SYSTEM_BUS_SOCKET: &str = "/run/dbus/system_bus_socket";
pub const RTKIT_SERVICE: &str = "org.freedesktop.RealtimeKit1";
pub const RTKIT_PATH: &str = "/org/freedesktop/RealtimeKit1";
/// Bounded startup budget for talking to `rtkit-daemon` so absent or stalled
/// system services never block compositor or renderer startup.
pub const RTKIT_TIMEOUT: Duration = Duration::from_millis(250);
/// `RLIMIT_RTTIME` hard limit (200 ms, clamped by `rtkit`'s `RTTimeUSecMax` and lower process hard
/// limits) before kernel `SIGKILL`.
/// Soft limit sits at half so `SIGXCPU` demotes promoted threads instead.
pub const TARGET_RTTIME_US: u64 = 200_000;
/// Target niceness for background compilation workers so they never preempt
/// frame-critical threads.
pub const BACKGROUND_WORKER_NICE: i32 = 10;

/// Most threads one process records for `SIGXCPU` demotion. A process
/// promotes at most two (the broker's loop and input thread); a thread finding
/// no free slot is not made realtime, so every realtime thread is demotable.
const MAX_REALTIME_THREADS: usize = 8;

/// Kernel thread ids of this process's promoted threads, read by the
/// `SIGXCPU` handler. Zero marks a free slot.
static REALTIME_TIDS: [AtomicI32; MAX_REALTIME_THREADS] =
    [const { AtomicI32::new(0) }; MAX_REALTIME_THREADS];

const RUNAWAY_NONE: u8 = 0;
/// The `SIGXCPU` handler demoted the recorded threads; not yet reported.
const RUNAWAY_DEMOTED: u8 = 1;
const RUNAWAY_REPORTED: u8 = 2;
static RUNAWAY_STATE: AtomicU8 = AtomicU8::new(RUNAWAY_NONE);

/// `sched_attr` flag keeping `SCHED_RESET_ON_FORK`, which an unprivileged
/// thread may set but never clear.
const SCHED_FLAG_RESET_ON_FORK: u64 = 0x01;

const RTKIT_WATCHDOG: crate::clock::Watchdog = crate::clock::Watchdog::named("realtime.rtkit");

/// Frame-critical thread roles eligible for bounded `SCHED_RR` promotion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RealtimeRole {
    /// Physical libinput reader thread (`seeddesk-input`).
    InputThread,
    BrokerKmsLoop,
    RendererSubmitThread,
}

impl RealtimeRole {
    /// Requested `SCHED_RR` priority before clamping against `rtkit`'s
    /// `MaxRealtimePriority`.
    #[must_use]
    pub const fn target_priority(self) -> u32 {
        match self {
            Self::InputThread => 10,
            Self::BrokerKmsLoop => 8,
            Self::RendererSubmitThread => 6,
        }
    }

    /// Content-free diagnostic role label.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InputThread => "seeddesk-input",
            Self::BrokerKmsLoop => "broker-kms-loop",
            Self::RendererSubmitThread => "renderer-submit",
        }
    }
}

/// Structured, strictly content-free outcome of [`promote_current_thread`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromotionOutcome {
    /// Promoted via `rtkit` to `SCHED_RR | SCHED_RESET_ON_FORK` with
    /// `RLIMIT_RTTIME` applied beforehand.
    Realtime { priority: u32, rttime_us: u64 },
    /// Fell back to a favoured `SCHED_OTHER` niceness via `rtkit` or SeedDesk's
    /// priority service.
    HighPriority { nice: i32 },
    /// Thread scheduling was left unchanged; startup continues normally.
    Unchanged { reason: &'static str },
}

/// Structured, strictly content-free outcome of [`demote_background_worker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemotionOutcome {
    /// Thread is running under `SCHED_OTHER` at least as demoted as
    /// [`BACKGROUND_WORKER_NICE`].
    Demoted {
        nice: i32,
        reset_from_realtime: bool,
    },
    Unchanged {
        reason: &'static str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtkitLimits {
    pub max_realtime_priority: i32,
    pub min_nice_level: i32,
    pub rttime_usec_max: i64,
}

/// Clamp requested `SCHED_RR` priority against `rtkit`'s `MaxRealtimePriority`; returns `None` if
/// either is `<= 0` (POSIX `SCHED_RR` starts at `1`).
#[must_use]
pub fn clamp_realtime_priority(target: u32, max_rt_priority: i32) -> Option<u32> {
    if target == 0 || max_rt_priority <= 0 {
        return None;
    }
    Some(target.min(max_rt_priority as u32))
}

#[must_use]
pub fn clamp_rttime_us(rtkit_rttime_max: i64) -> Option<u64> {
    if rtkit_rttime_max <= 0 {
        return None;
    }
    Some(TARGET_RTTIME_US.min(rtkit_rttime_max as u64))
}

/// Clamp `rtkit`'s `MinNiceLevel` against [`HIGHEST_PRIORITY_NICE`] (`-10`).
/// Returns `None` if `rtkit` permits no negative niceness, preventing fallback from making a thread
/// less favoured than default `0`.
#[must_use]
pub fn clamp_high_priority_nice(min_nice: i32) -> Option<i32> {
    if min_nice >= 0 {
        return None;
    }
    Some(min_nice.max(HIGHEST_PRIORITY_NICE))
}

#[must_use]
pub fn current_tid() -> u64 {
    // SAFETY: `SYS_gettid` takes no pointer arguments and always returns the
    // calling thread's positive kernel thread ID on Linux.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    u64::try_from(tid).unwrap_or(0)
}

/// Promote the calling thread for [`RealtimeRole`]: tries `rtkit` `SCHED_RR` (setting
/// `RLIMIT_RTTIME` before `MakeThreadRealtime`), then `rtkit` `MakeThreadHighPriority`, then
/// direct/SeedDesk `process_priority` (`nice = -10`).
/// Never panics or stalls startup.
#[must_use]
pub fn promote_current_thread(role: RealtimeRole) -> PromotionOutcome {
    let tid = current_tid();
    if tid == 0 {
        return PromotionOutcome::Unchanged {
            reason: "invalid_tid",
        };
    }
    // Record thread and install SIGXCPU handler before setting RLIMIT_RTTIME, or SIGXCPU kills the
    // process.
    let slot = libc::pid_t::try_from(tid)
        .ok()
        .and_then(record_realtime_thread);
    let demotable = slot.is_some()
        && install_sigxcpu_handler()
        && RUNAWAY_STATE.load(Ordering::Acquire) == RUNAWAY_NONE;
    let mut transport = SystemRtkitTransport::connect(Path::new(SYSTEM_BUS_SOCKET), RTKIT_TIMEOUT);
    let outcome = promote_thread_with(
        role,
        tid,
        &mut transport,
        |us| {
            if demotable {
                apply_rttime_rlimit(us)
            } else {
                Err(io::Error::other("runaway demotion unavailable"))
            }
        },
        apply_fallback_high_priority,
    );
    if let Some(slot) = slot {
        if matches!(outcome, PromotionOutcome::Realtime { .. }) {
            restore::remember_current_thread(role, tid, slot);
        } else {
            slot.store(0, Ordering::Release);
        }
    }
    outcome
}

/// How many times the calling thread has slept (`ru_nvcsw`), or `None` when
/// the kernel does not say. Async-signal-safe.
#[must_use]
pub fn voluntary_switches() -> Option<u64> {
    // SAFETY: an all-zero `rusage` is valid, and the raw call only writes to
    // it; `RUSAGE_THREAD` reads the calling thread alone.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is a writable `rusage` for the duration of the call.
    if unsafe { libc::syscall(libc::SYS_getrusage, libc::RUSAGE_THREAD, &raw mut usage) } != 0 {
        return None;
    }
    u64::try_from(usage.ru_nvcsw).ok()
}

/// First length of the sleep [`rest_current_thread`] takes; doubled for each
/// further try.
const REST_NANOS: i64 = 50_000;
/// Sleeps tried before giving up: a signal can end one before it blocks.
const REST_TRIES: u32 = 4;

/// Block the calling thread briefly, so the kernel starts a realtime thread's
/// `RLIMIT_RTTIME` count again: it zeroes the count when the thread wakes as a
/// realtime thread, and only then. False when the thread could not be shown to
/// have slept. Async-signal-safe.
pub fn rest_current_thread() -> bool {
    rest_with(voluntary_switches, |nanos| {
        let pause = libc::timespec {
            tv_sec: 0,
            tv_nsec: nanos,
        };
        // sleep: exempt sleeping is the event itself: only the thread's own block resets the kernel's count.
        // SAFETY: `pause` is a valid relative time, and no remainder is asked for.
        unsafe {
            libc::syscall(
                libc::SYS_clock_nanosleep,
                libc::CLOCK_MONOTONIC,
                0,
                &raw const pause,
                std::ptr::null_mut::<libc::timespec>(),
            );
        }
    })
}

fn rest_with(switches: impl Fn() -> Option<u64>, mut sleep: impl FnMut(i64)) -> bool {
    let before = switches();
    for attempt in 0..REST_TRIES {
        sleep(REST_NANOS << attempt);
        if before.is_none() {
            return false;
        }
        if switches() > before {
            return true;
        }
    }
    false
}

/// Whether `RLIMIT_RTTIME`'s soft limit caused all promoted threads to be demoted to `SCHED_OTHER`.
/// Returns `true` once per demotion so a main loop logs one diagnostic, and again only after
/// threads are restored.
#[must_use]
pub fn take_runaway_demotion() -> bool {
    RUNAWAY_STATE
        .compare_exchange(
            RUNAWAY_DEMOTED,
            RUNAWAY_REPORTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
}

fn record_realtime_thread(tid: libc::pid_t) -> Option<&'static AtomicI32> {
    REALTIME_TIDS.iter().find(|slot| {
        slot.compare_exchange(0, tid, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    })
}

fn install_sigxcpu_handler() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| {
        // SAFETY: an all-zero `sigaction` is a valid initial value; the fields
        // the call reads are set below.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction =
            demote_realtime_threads_on_sigxcpu as extern "C" fn(libc::c_int) as usize;
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: `action.sa_mask` is a valid, writable signal set, and the
        // handler is async-signal-safe: atomics and raw syscalls only.
        unsafe {
            libc::sigemptyset(&raw mut action.sa_mask);
            libc::sigaction(libc::SIGXCPU, &raw const action, std::ptr::null_mut()) == 0
        }
    })
}

/// `SIGXCPU` handler: let a recorded thread sleep once while it is still
/// realtime, since the kernel zeroes its realtime count only then and a later
/// promotion would otherwise find it spent; then move every recorded thread
/// back to `SCHED_OTHER`, put the soft limit the kernel raised back below the
/// hard one, then publish the demotion. No allocation, locks or logging.
extern "C" fn demote_realtime_threads_on_sigxcpu(_signal: libc::c_int) {
    // SAFETY: `__errno_location` returns the calling thread's errno slot,
    // restored so the interrupted code never sees the handler's syscalls.
    let errno = unsafe { libc::__errno_location() };
    // SAFETY: `errno` points at the calling thread's live errno.
    let saved_errno = unsafe { *errno };
    let current = libc::pid_t::try_from(current_tid()).unwrap_or(0);
    if current > 0
        && REALTIME_TIDS
            .iter()
            .any(|slot| slot.load(Ordering::Acquire) == current)
    {
        rest_current_thread();
    }
    for slot in &REALTIME_TIDS {
        let tid = slot.load(Ordering::Acquire);
        if tid > 0 {
            demote_thread_to_normal(tid);
        }
    }
    restore_soft_rttime();
    let _ = RUNAWAY_STATE.compare_exchange(
        RUNAWAY_NONE,
        RUNAWAY_DEMOTED,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    // SAFETY: as above.
    unsafe { *errno = saved_errno };
}

/// Put `RLIMIT_RTTIME`'s soft limit back to half the hard one. The kernel
/// raises the soft limit by a second whenever it sends `SIGXCPU`, past the
/// hard limit, where the next runaway would be killed without a signal. A
/// thread that could not be demoted meets `SIGXCPU` again on its next tick.
/// Async-signal-safe: `prlimit64(2)` takes the calling process as zero.
fn restore_soft_rttime() -> bool {
    let mut current = libc::rlimit64 {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the raw call only writes to `current`, which is a writable
    // `rlimit64`; a null new limit changes nothing.
    let read = unsafe {
        libc::syscall(
            libc::SYS_prlimit64,
            0,
            libc::RLIMIT_RTTIME,
            std::ptr::null::<libc::rlimit64>(),
            &raw mut current,
        )
    };
    if read != 0 || current.rlim_max == libc::RLIM64_INFINITY {
        return false;
    }
    let limit = rttime_rlimit(current.rlim_max);
    let limit = libc::rlimit64 {
        rlim_cur: limit.rlim_cur,
        rlim_max: limit.rlim_max,
    };
    // SAFETY: `limit` is an initialized `rlimit64`; no old limit is asked for.
    let set = unsafe {
        libc::syscall(
            libc::SYS_prlimit64,
            0,
            libc::RLIMIT_RTTIME,
            &raw const limit,
            std::ptr::null_mut::<libc::rlimit64>(),
        )
    };
    set == 0
}

/// Kernel `struct sched_attr`, first version (48 bytes).
#[repr(C)]
struct SchedAttr {
    size: u32,
    policy: u32,
    flags: u64,
    nice: i32,
    priority: u32,
    runtime: u64,
    deadline: u64,
    period: u64,
}

/// Move `tid` to `SCHED_OTHER`, keeping its niceness and reset-on-fork: an
/// unprivileged thread may not lower its nice value or clear that flag.
fn demote_thread_to_normal(tid: libc::pid_t) -> bool {
    // SAFETY: integer arguments only. The raw syscall returns `20 - nice`, so
    // a negative result is always an error.
    let raw_priority = unsafe { libc::syscall(libc::SYS_getpriority, libc::PRIO_PROCESS, tid) };
    let Ok(raw_priority) = i32::try_from(raw_priority) else {
        return false;
    };
    if raw_priority < 0 {
        return false;
    }
    let attr = SchedAttr {
        size: std::mem::size_of::<SchedAttr>() as u32,
        policy: libc::SCHED_OTHER as u32,
        flags: SCHED_FLAG_RESET_ON_FORK,
        nice: 20 - raw_priority,
        priority: 0,
        runtime: 0,
        deadline: 0,
        period: 0,
    };
    // SAFETY: `attr` is an initialized `sched_attr` whose `size` field names
    // its length, valid for the duration of the call.
    unsafe { libc::syscall(libc::SYS_sched_setattr, tid, &raw const attr, 0u32) == 0 }
}

/// Demote the calling thread to `SCHED_OTHER` (if currently `SCHED_RR` or
/// `SCHED_FIFO`) and at least `nice = +10` so shader/pipeline compilation
/// workers never preempt frame-critical threads.
#[must_use]
pub fn demote_background_worker() -> DemotionOutcome {
    let mut reset_from_realtime = false;
    // SAFETY: `sched_getscheduler(0)` queries the calling thread and takes no pointers.
    let policy = unsafe { libc::sched_getscheduler(0) };
    if policy < 0 {
        return DemotionOutcome::Unchanged {
            reason: "sched_getscheduler_failed",
        };
    }
    let base_policy = policy & !libc::SCHED_RESET_ON_FORK;
    if base_policy == libc::SCHED_RR || base_policy == libc::SCHED_FIFO {
        let param = libc::sched_param { sched_priority: 0 };
        // SAFETY: `param` is a valid, initialized `libc::sched_param` with
        // priority 0, which Linux requires for `SCHED_OTHER`.
        if unsafe { libc::sched_setscheduler(0, libc::SCHED_OTHER, &raw const param) } != 0 {
            return DemotionOutcome::Unchanged {
                reason: "sched_setscheduler_failed",
            };
        }
        reset_from_realtime = true;
    }

    // Keep existing niceness >= +10; raising priority back to +10 fails with EACCES unprivileged.
    if let Some(current) = current_thread_nice().filter(|&nice| nice >= BACKGROUND_WORKER_NICE) {
        return DemotionOutcome::Demoted {
            nice: current,
            reset_from_realtime,
        };
    }

    if set_current_thread_nice(BACKGROUND_WORKER_NICE).is_err() {
        return DemotionOutcome::Unchanged {
            reason: "setpriority_failed",
        };
    }

    DemotionOutcome::Demoted {
        nice: BACKGROUND_WORKER_NICE,
        reset_from_realtime,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RtkitError {
    Unavailable(&'static str),
    TimedOut,
    Refused,
    Protocol,
}

trait RtkitTransport {
    fn call(&mut self, request: Message) -> Result<Message, RtkitError>;
}

enum SystemRtkitTransport {
    Connected(DbusRtkitTransport),
    Failed(RtkitError),
}

impl SystemRtkitTransport {
    fn connect(socket: &Path, timeout: Duration) -> Self {
        let deadline = RTKIT_WATCHDOG.deadline(timeout);
        if RTKIT_WATCHDOG.expired(deadline) {
            return Self::Failed(RtkitError::TimedOut);
        }
        let stream = match crate::unix_socket::connect_until(socket, RTKIT_WATCHDOG, deadline, None)
        {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                return Self::Failed(RtkitError::TimedOut);
            }
            Err(_) => {
                return Self::Failed(RtkitError::Unavailable("system_bus_unavailable"));
            }
        };
        // SAFETY: `getuid` takes no arguments and cannot fail.
        let uid = unsafe { libc::getuid() };
        match Connection::authenticate_stream(stream, uid) {
            Ok(bus) => Self::Connected(DbusRtkitTransport::new(bus, deadline)),
            Err(_) => Self::Failed(RtkitError::Unavailable("system_bus_auth_failed")),
        }
    }
}

impl RtkitTransport for SystemRtkitTransport {
    fn call(&mut self, request: Message) -> Result<Message, RtkitError> {
        match self {
            Self::Connected(transport) => transport.call(request),
            Self::Failed(error) => Err(*error),
        }
    }
}

struct DbusRtkitTransport {
    bus: EndOnDrop<Connection>,
    deadline: Instant,
}

impl DbusRtkitTransport {
    fn new(bus: Connection, deadline: Instant) -> Self {
        Self {
            bus: EndOnDrop::new(bus),
            deadline,
        }
    }
}

impl RtkitTransport for DbusRtkitTransport {
    fn call(&mut self, request: Message) -> Result<Message, RtkitError> {
        if RTKIT_WATCHDOG.expired(self.deadline) {
            return Err(RtkitError::TimedOut);
        }
        let serial = self
            .bus
            .send(request)
            .map_err(|_| RtkitError::Unavailable("rtkit_send_failed"))?;
        loop {
            if RTKIT_WATCHDOG.expired(self.deadline) {
                return Err(RtkitError::TimedOut);
            }
            self.bus
                .flush()
                .map_err(|_| RtkitError::Unavailable("rtkit_flush_failed"))?;
            let messages = self
                .bus
                .receive()
                .map_err(|_| RtkitError::Unavailable("rtkit_receive_failed"))?;
            for reply in messages {
                if reply.reply_serial == Some(serial) {
                    return Ok(reply);
                }
            }
            if self.bus.is_closed() {
                return Err(RtkitError::Unavailable("rtkit_bus_closed"));
            }
            let remaining = RTKIT_WATCHDOG.remaining(self.deadline);
            if remaining.is_zero() {
                return Err(RtkitError::TimedOut);
            }
            self.bus
                .wait(Some(remaining.min(Duration::from_millis(25))));
        }
    }
}

fn promote_thread_with<T, R, F>(
    role: RealtimeRole,
    tid: u64,
    transport: &mut T,
    mut set_rttime: R,
    mut fallback_high_priority: F,
) -> PromotionOutcome
where
    T: RtkitTransport,
    R: FnMut(u64) -> io::Result<u64>,
    F: FnMut() -> Option<i32>,
{
    let mut failure_reason;

    match query_rtkit_limits(transport) {
        Ok(limits) => {
            if let (Some(priority), Some(requested_rttime_us)) = (
                clamp_realtime_priority(role.target_priority(), limits.max_realtime_priority),
                clamp_rttime_us(limits.rttime_usec_max),
            ) {
                // rtkit requires RLIMIT_RTTIME to be set before MakeThreadRealtime.
                match set_rttime(requested_rttime_us) {
                    Ok(effective_rttime_us) if effective_rttime_us > 0 => {
                        match request_make_thread_realtime(transport, tid, priority) {
                            Ok(()) => {
                                return PromotionOutcome::Realtime {
                                    priority,
                                    rttime_us: effective_rttime_us,
                                };
                            }
                            Err(RtkitError::TimedOut) => {
                                failure_reason = "rtkit_timeout";
                            }
                            Err(RtkitError::Refused) => {
                                failure_reason = "rtkit_realtime_refused";
                            }
                            Err(RtkitError::Protocol) => {
                                failure_reason = "rtkit_protocol_error";
                            }
                            Err(RtkitError::Unavailable(reason)) => {
                                failure_reason = reason;
                            }
                        }
                    }
                    Ok(_) | Err(_) => {
                        failure_reason = "rlimit_rttime_failed";
                    }
                }
            } else {
                failure_reason = "rtkit_limits_zero";
            }

            // If rtkit is still reachable (i.e. did not time out or lose the bus),
            // try its high-priority nice path before falling back to SeedDesk's
            // own priority helper.
            if failure_reason != "rtkit_timeout"
                && !matches!(
                    failure_reason,
                    "rtkit_send_failed"
                        | "rtkit_flush_failed"
                        | "rtkit_receive_failed"
                        | "rtkit_bus_closed"
                )
            {
                if let Some(nice) = clamp_high_priority_nice(limits.min_nice_level) {
                    match request_make_thread_high_priority(transport, tid, nice) {
                        Ok(()) => return PromotionOutcome::HighPriority { nice },
                        Err(RtkitError::TimedOut) => failure_reason = "rtkit_timeout",
                        Err(RtkitError::Refused) => failure_reason = "rtkit_refused",
                        Err(RtkitError::Protocol) => failure_reason = "rtkit_protocol_error",
                        Err(RtkitError::Unavailable(reason)) => failure_reason = reason,
                    }
                }
            }
        }
        Err(RtkitError::TimedOut) => failure_reason = "rtkit_timeout",
        Err(RtkitError::Refused) => failure_reason = "rtkit_unavailable",
        Err(RtkitError::Protocol) => failure_reason = "rtkit_protocol_error",
        Err(RtkitError::Unavailable(reason)) => failure_reason = reason,
    }

    if let Some(nice) = fallback_high_priority() {
        return PromotionOutcome::HighPriority { nice };
    }

    PromotionOutcome::Unchanged {
        reason: failure_reason,
    }
}

fn query_rtkit_limits(transport: &mut impl RtkitTransport) -> Result<RtkitLimits, RtkitError> {
    let max_realtime_priority = query_property_i32(transport, "MaxRealtimePriority")?;
    let min_nice_level = query_property_i32(transport, "MinNiceLevel")?;
    let rttime_usec_max = query_property_i64(transport, "RTTimeUSecMax")?;
    Ok(RtkitLimits {
        max_realtime_priority,
        min_nice_level,
        rttime_usec_max,
    })
}

fn query_property_i32(
    transport: &mut impl RtkitTransport,
    property: &str,
) -> Result<i32, RtkitError> {
    let reply = send_property_get(transport, property)?;
    match reply.body.as_slice() {
        [Value::Variant(value)] => match value.as_ref() {
            Value::Int32(value) => Ok(*value),
            _ => Err(RtkitError::Protocol),
        },
        _ => Err(RtkitError::Protocol),
    }
}

fn query_property_i64(
    transport: &mut impl RtkitTransport,
    property: &str,
) -> Result<i64, RtkitError> {
    let reply = send_property_get(transport, property)?;
    match reply.body.as_slice() {
        [Value::Variant(value)] => match value.as_ref() {
            Value::Int64(value) => Ok(*value),
            _ => Err(RtkitError::Protocol),
        },
        _ => Err(RtkitError::Protocol),
    }
}

fn send_property_get(
    transport: &mut impl RtkitTransport,
    property: &str,
) -> Result<Message, RtkitError> {
    let request =
        Message::call(RTKIT_SERVICE, RTKIT_PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
            Value::Str(RTKIT_SERVICE.to_owned()),
            Value::Str(property.to_owned()),
        ]);
    let reply = transport.call(request)?;
    match reply.kind {
        MessageKind::MethodReturn => Ok(reply),
        MessageKind::Error => Err(RtkitError::Refused),
        _ => Err(RtkitError::Protocol),
    }
}

fn request_make_thread_realtime(
    transport: &mut impl RtkitTransport,
    tid: u64,
    priority: u32,
) -> Result<(), RtkitError> {
    let request = Message::call(
        RTKIT_SERVICE,
        RTKIT_PATH,
        RTKIT_SERVICE,
        "MakeThreadRealtime",
    )
    .with_body(vec![Value::Uint64(tid), Value::Uint32(priority)]);
    let reply = transport.call(request)?;
    match reply.kind {
        MessageKind::MethodReturn if reply.body.is_empty() => Ok(()),
        MessageKind::Error => Err(RtkitError::Refused),
        _ => Err(RtkitError::Protocol),
    }
}

fn request_make_thread_high_priority(
    transport: &mut impl RtkitTransport,
    tid: u64,
    nice: i32,
) -> Result<(), RtkitError> {
    let request = Message::call(
        RTKIT_SERVICE,
        RTKIT_PATH,
        RTKIT_SERVICE,
        "MakeThreadHighPriority",
    )
    .with_body(vec![Value::Uint64(tid), Value::Int32(nice)]);
    let reply = transport.call(request)?;
    match reply.kind {
        MessageKind::MethodReturn if reply.body.is_empty() => Ok(()),
        MessageKind::Error => Err(RtkitError::Refused),
        _ => Err(RtkitError::Protocol),
    }
}

fn apply_rttime_rlimit(requested_us: u64) -> io::Result<u64> {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `current` is an aligned, writable `libc::rlimit` valid for the
    // duration of the `getrlimit` call.
    if unsafe { libc::getrlimit(libc::RLIMIT_RTTIME, &raw mut current) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let effective_us = if current.rlim_max == libc::RLIM_INFINITY {
        requested_us
    } else {
        requested_us.min(current.rlim_max)
    };
    if effective_us == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "RLIMIT_RTTIME hard limit is zero",
        ));
    }
    let limit = rttime_rlimit(effective_us);
    // SAFETY: `limit` is an aligned, initialized `libc::rlimit` valid for the
    // duration of the `setrlimit` call.
    if unsafe { libc::setrlimit(libc::RLIMIT_RTTIME, &raw const limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(effective_us)
}

/// The `RLIMIT_RTTIME` pair for a realtime budget of `hard_us`: the soft limit
/// at half, so the kernel's `SIGXCPU` reaches the demotion handler well before
/// the hard limit's `SIGKILL`.
fn rttime_rlimit(hard_us: u64) -> libc::rlimit {
    libc::rlimit {
        rlim_cur: (hard_us / 2).max(1),
        rlim_max: hard_us,
    }
}

fn set_current_thread_nice(nice: i32) -> io::Result<()> {
    // SAFETY: `setpriority` takes only integer arguments; `PRIO_PROCESS` with
    // `who = 0` adjusts only the calling thread on Linux.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn current_thread_nice() -> Option<i32> {
    let stat = fs::read_to_string("/proc/thread-self/stat").ok()?;
    parse_stat_nice(&stat)
}

fn parse_stat_nice(stat: &str) -> Option<i32> {
    let (_, tail) = stat.rsplit_once(')')?;
    // Field 19 of `/proc/<pid>/stat` is `nice`; field 3 (`state`) is index 0
    // after `)`, so `nice` sits at index 16.
    tail.split_whitespace().nth(16)?.parse::<i32>().ok()
}

fn apply_fallback_high_priority() -> Option<i32> {
    let target_nice = HIGHEST_PRIORITY_NICE;
    if set_current_thread_nice(target_nice).is_ok() {
        return Some(target_nice);
    }

    let pid = std::process::id();
    let start_ticks = crate::process_facts::reference(Path::new("/proc/self"), pid)
        .ok()
        .flatten()?
        .start_ticks;

    if let Ok(pidfd) = crate::process_priority::open_pidfd(pid) {
        if matches!(
            crate::privileged_service::priority(&pidfd, start_ticks, target_nice),
            Ok(PriorityOutcome::Applied)
        ) {
            return Some(target_nice);
        }
    }

    if let Some(socket_path) = std::env::var_os(PROCESS_PRIORITY_SOCKET_ENV) {
        if request_process_priority_socket(
            Path::new(&socket_path),
            PriorityRequest {
                pid,
                start_ticks,
                nice: target_nice,
            },
        ) {
            return Some(target_nice);
        }
    }

    None
}

fn request_process_priority_socket(path: &Path, request: PriorityRequest) -> bool {
    let deadline = RTKIT_WATCHDOG.deadline(RTKIT_TIMEOUT);
    let Ok(stream) = crate::unix_socket::connect_until(path, RTKIT_WATCHDOG, deadline, None) else {
        return false;
    };
    let stream = EndOnDrop::new(stream);
    let Ok(mut watched) = crate::unix_socket::Watched::new(
        &stream,
        RTKIT_WATCHDOG,
        Some(RTKIT_TIMEOUT),
        Some(RTKIT_TIMEOUT),
    ) else {
        return false;
    };
    if watched.write_all(&request.encode()).is_err() {
        return false;
    }
    let mut reply = [0u8; 1];
    if watched.read_exact(&mut reply).is_err() {
        return false;
    }
    PriorityOutcome::from_byte(reply[0]) == Some(PriorityOutcome::Applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        collections::VecDeque,
        os::unix::net::{UnixListener, UnixStream},
        sync::mpsc,
        thread,
    };

    pub(super) struct ScriptedTransport {
        responses: VecDeque<Result<Message, RtkitError>>,
        events: std::rc::Rc<RefCell<Vec<String>>>,
        pub(super) requests: Vec<Message>,
    }

    impl ScriptedTransport {
        pub(super) fn new(
            responses: Vec<Result<Message, RtkitError>>,
            events: std::rc::Rc<RefCell<Vec<String>>>,
        ) -> Self {
            Self {
                responses: responses.into(),
                events,
                requests: Vec::new(),
            }
        }
    }

    impl RtkitTransport for ScriptedTransport {
        fn call(&mut self, request: Message) -> Result<Message, RtkitError> {
            let member = request.member.as_deref().unwrap_or("<unknown>");
            if member == "Get" {
                if let Some(Value::Str(prop)) = request.body.get(1) {
                    self.events.borrow_mut().push(format!("get:{prop}"));
                }
            } else {
                self.events.borrow_mut().push(format!("call:{member}"));
            }
            self.requests.push(request);
            self.responses
                .pop_front()
                .expect("unexpected extra rtkit call in scripted transport")
        }
    }

    pub(super) fn prop_reply(value: Value) -> Result<Message, RtkitError> {
        let mut msg = Message::call(RTKIT_SERVICE, RTKIT_PATH, PROPERTIES_INTERFACE, "Get");
        msg.serial = 1;
        Ok(Message::reply_to(
            &msg,
            vec![Value::Variant(Box::new(value))],
        ))
    }

    pub(super) fn empty_reply() -> Result<Message, RtkitError> {
        let mut msg = Message::call(
            RTKIT_SERVICE,
            RTKIT_PATH,
            RTKIT_SERVICE,
            "MakeThreadRealtime",
        );
        msg.serial = 1;
        Ok(Message::reply_to(&msg, Vec::new()))
    }

    pub(super) fn error_reply(name: &str) -> Result<Message, RtkitError> {
        let mut msg = Message::call(
            RTKIT_SERVICE,
            RTKIT_PATH,
            RTKIT_SERVICE,
            "MakeThreadRealtime",
        );
        msg.serial = 1;
        Ok(Message::error_to(&msg, name, "refused"))
    }

    #[test]
    fn pure_clamping_helpers_enforce_rtkit_and_seeddesk_bounds() {
        assert_eq!(clamp_realtime_priority(10, 20), Some(10));
        assert_eq!(clamp_realtime_priority(10, 5), Some(5));
        assert_eq!(clamp_realtime_priority(8, 8), Some(8));
        assert_eq!(clamp_realtime_priority(6, 0), None);
        assert_eq!(clamp_realtime_priority(6, -1), None);
        assert_eq!(clamp_realtime_priority(0, 20), None);

        assert_eq!(clamp_rttime_us(500_000), Some(TARGET_RTTIME_US));
        assert_eq!(clamp_rttime_us(200_000), Some(200_000));
        assert_eq!(clamp_rttime_us(125_000), Some(125_000));
        assert_eq!(clamp_rttime_us(0), None);
        assert_eq!(clamp_rttime_us(-10), None);

        assert_eq!(clamp_high_priority_nice(-20), Some(HIGHEST_PRIORITY_NICE));
        assert_eq!(clamp_high_priority_nice(-15), Some(-10));
        assert_eq!(clamp_high_priority_nice(-10), Some(-10));
        assert_eq!(clamp_high_priority_nice(-5), Some(-5));
        assert_eq!(clamp_high_priority_nice(0), None);
        assert_eq!(clamp_high_priority_nice(5), None);
    }

    #[test]
    fn roles_have_expected_target_priorities() {
        assert_eq!(RealtimeRole::InputThread.target_priority(), 10);
        assert_eq!(RealtimeRole::BrokerKmsLoop.target_priority(), 8);
        assert_eq!(RealtimeRole::RendererSubmitThread.target_priority(), 6);
    }

    #[test]
    fn realtime_promotion_sets_rlimit_before_calling_rtkit_and_clamps_limits() {
        let events = std::rc::Rc::new(RefCell::new(Vec::new()));
        let mut transport = ScriptedTransport::new(
            vec![
                prop_reply(Value::Int32(7)),
                prop_reply(Value::Int32(-15)),
                prop_reply(Value::Int64(150_000)),
                empty_reply(),
            ],
            events.clone(),
        );
        let rlimit_events = events.clone();
        let outcome = promote_thread_with(
            RealtimeRole::InputThread,
            4242,
            &mut transport,
            move |us| {
                rlimit_events.borrow_mut().push(format!("rlimit:{us}"));
                Ok(us)
            },
            || panic!("fallback must not run when rtkit realtime succeeds"),
        );

        assert_eq!(
            outcome,
            PromotionOutcome::Realtime {
                priority: 7,
                rttime_us: 150_000,
            }
        );
        assert_eq!(
            *events.borrow(),
            vec![
                "get:MaxRealtimePriority",
                "get:MinNiceLevel",
                "get:RTTimeUSecMax",
                "rlimit:150000",
                "call:MakeThreadRealtime",
            ]
        );
        let rt_call = transport.requests.last().expect("MakeThreadRealtime call");
        assert_eq!(rt_call.member.as_deref(), Some("MakeThreadRealtime"));
        assert_eq!(rt_call.body, vec![Value::Uint64(4242), Value::Uint32(7)]);
    }

    #[test]
    fn realtime_refusal_falls_back_to_rtkit_high_priority_with_clamped_nice() {
        let events = std::rc::Rc::new(RefCell::new(Vec::new()));
        let mut transport = ScriptedTransport::new(
            vec![
                prop_reply(Value::Int32(20)),
                prop_reply(Value::Int32(-15)),
                prop_reply(Value::Int64(200_000)),
                error_reply("org.freedesktop.DBus.Error.AccessDenied"),
                empty_reply(),
            ],
            events.clone(),
        );
        let rlimit_events = events.clone();
        let outcome = promote_thread_with(
            RealtimeRole::BrokerKmsLoop,
            9001,
            &mut transport,
            move |us| {
                rlimit_events.borrow_mut().push(format!("rlimit:{us}"));
                Ok(us)
            },
            || {
                panic!(
                    "process_priority fallback must not run when MakeThreadHighPriority succeeds"
                )
            },
        );

        assert_eq!(outcome, PromotionOutcome::HighPriority { nice: -10 });
        assert_eq!(
            *events.borrow(),
            vec![
                "get:MaxRealtimePriority",
                "get:MinNiceLevel",
                "get:RTTimeUSecMax",
                "rlimit:200000",
                "call:MakeThreadRealtime",
                "call:MakeThreadHighPriority",
            ]
        );
        let hp_call = transport
            .requests
            .last()
            .expect("MakeThreadHighPriority call");
        assert_eq!(hp_call.member.as_deref(), Some("MakeThreadHighPriority"));
        assert_eq!(hp_call.body, vec![Value::Uint64(9001), Value::Int32(-10)]);
    }

    #[test]
    fn rlimit_failure_skips_make_thread_realtime_and_falls_back_cleanly() {
        let events = std::rc::Rc::new(RefCell::new(Vec::new()));
        let mut transport = ScriptedTransport::new(
            vec![
                prop_reply(Value::Int32(20)),
                prop_reply(Value::Int32(-6)),
                prop_reply(Value::Int64(200_000)),
                empty_reply(),
            ],
            events.clone(),
        );
        let rlimit_events = events.clone();
        let outcome = promote_thread_with(
            RealtimeRole::RendererSubmitThread,
            777,
            &mut transport,
            move |_| {
                rlimit_events.borrow_mut().push("rlimit:err".to_owned());
                Err(io::Error::from_raw_os_error(libc::EPERM))
            },
            || panic!("MakeThreadHighPriority should succeed first"),
        );

        assert_eq!(outcome, PromotionOutcome::HighPriority { nice: -6 });
        assert_eq!(
            *events.borrow(),
            vec![
                "get:MaxRealtimePriority",
                "get:MinNiceLevel",
                "get:RTTimeUSecMax",
                "rlimit:err",
                "call:MakeThreadHighPriority",
            ]
        );
    }

    #[test]
    fn unavailable_or_timed_out_rtkit_falls_back_to_process_priority_or_unchanged() {
        let events = std::rc::Rc::new(RefCell::new(Vec::new()));
        let mut unavailable = ScriptedTransport::new(
            vec![Err(RtkitError::Unavailable("system_bus_unavailable"))],
            events.clone(),
        );
        let outcome = promote_thread_with(
            RealtimeRole::BrokerKmsLoop,
            100,
            &mut unavailable,
            |_| panic!("rlimit must not be called when rtkit is unavailable"),
            || Some(HIGHEST_PRIORITY_NICE),
        );
        assert_eq!(
            outcome,
            PromotionOutcome::HighPriority {
                nice: HIGHEST_PRIORITY_NICE
            }
        );

        let mut timed_out = ScriptedTransport::new(vec![Err(RtkitError::TimedOut)], events.clone());
        let outcome = promote_thread_with(
            RealtimeRole::InputThread,
            101,
            &mut timed_out,
            |_| panic!("rlimit must not be called after timeout"),
            || None,
        );
        assert_eq!(
            outcome,
            PromotionOutcome::Unchanged {
                reason: "rtkit_timeout"
            }
        );
    }

    #[test]
    fn dbus_wire_round_trip_and_timeout_on_unresponsive_peer() {
        let (client, server) = UnixStream::pair().expect("socket pair");
        let server_thread = thread::spawn(move || {
            let mut peer = EndOnDrop::new(Connection::from_peer(server).expect("peer bus"));
            let mut handled = 0usize;
            while handled < 4 {
                let messages = peer.receive().expect("receive");
                if messages.is_empty() {
                    peer.wait(Some(Duration::from_millis(50)));
                    continue;
                }
                for request in messages {
                    let reply = match (request.member.as_deref(), request.body.as_slice()) {
                        (Some("Get"), [Value::Str(_), Value::Str(prop)])
                            if prop == "MaxRealtimePriority" =>
                        {
                            Message::reply_to(
                                &request,
                                vec![Value::Variant(Box::new(Value::Int32(20)))],
                            )
                        }
                        (Some("Get"), [Value::Str(_), Value::Str(prop)])
                            if prop == "MinNiceLevel" =>
                        {
                            Message::reply_to(
                                &request,
                                vec![Value::Variant(Box::new(Value::Int32(-15)))],
                            )
                        }
                        (Some("Get"), [Value::Str(_), Value::Str(prop)])
                            if prop == "RTTimeUSecMax" =>
                        {
                            Message::reply_to(
                                &request,
                                vec![Value::Variant(Box::new(Value::Int64(200_000)))],
                            )
                        }
                        (Some("MakeThreadRealtime"), [Value::Uint64(555), Value::Uint32(8)]) => {
                            Message::reply_to(&request, Vec::new())
                        }
                        other => panic!("unexpected wire request: {other:?}"),
                    };
                    peer.send_from_peer(reply).expect("send reply");
                    peer.flush().expect("flush reply");
                    handled += 1;
                }
            }
        });

        let client_bus = Connection::from_peer(client).expect("client bus");
        let mut transport =
            DbusRtkitTransport::new(client_bus, RTKIT_WATCHDOG.deadline(Duration::from_secs(5)));
        let outcome =
            promote_thread_with(RealtimeRole::BrokerKmsLoop, 555, &mut transport, Ok, || {
                None
            });
        assert_eq!(
            outcome,
            PromotionOutcome::Realtime {
                priority: 8,
                rttime_us: 200_000,
            }
        );
        server_thread.join().expect("server thread");

        // An unresponsive peer with an already-elapsed deadline returns TimedOut
        // immediately without blocking startup.
        let (silent_client, _silent_server) = UnixStream::pair().expect("silent pair");
        let silent_bus = Connection::from_peer(silent_client).expect("silent client bus");
        let mut expired_transport =
            DbusRtkitTransport::new(silent_bus, RTKIT_WATCHDOG.deadline(Duration::ZERO));
        let outcome = promote_thread_with(
            RealtimeRole::InputThread,
            556,
            &mut expired_transport,
            |_| panic!("rlimit must not run on timeout"),
            || None,
        );
        assert_eq!(
            outcome,
            PromotionOutcome::Unchanged {
                reason: "rtkit_timeout"
            }
        );
    }

    #[test]
    fn process_priority_socket_fallback_decodes_applied_and_refused_outcomes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket_path = dir.path().join("process-priority");
        let listener = UnixListener::bind(&socket_path).expect("bind socket");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let req = crate::process_priority::read_request(&mut stream).expect("valid request");
            assert_eq!(req.nice, HIGHEST_PRIORITY_NICE);
            crate::process_priority::answer(&mut stream, PriorityOutcome::Applied).expect("answer");
        });

        assert!(request_process_priority_socket(
            &socket_path,
            PriorityRequest {
                pid: 4242,
                start_ticks: 99,
                nice: HIGHEST_PRIORITY_NICE,
            }
        ));
        server.join().expect("server");
    }

    #[test]
    fn demote_background_worker_lowers_spawned_thread_priority_without_affecting_caller() {
        let parent_nice_before = current_thread_nice().expect("read parent thread nice");
        let expected_worker_nice = parent_nice_before.max(BACKGROUND_WORKER_NICE);

        let worker = thread::spawn(move || {
            let outcome = demote_background_worker();
            // SAFETY: `sched_getscheduler(0)` queries the calling thread.
            let policy = unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
            let actual_nice = current_thread_nice().expect("read worker thread nice");
            (outcome, policy, actual_nice)
        });

        let (outcome, policy, actual_nice) = worker.join().expect("worker join");
        assert_eq!(policy, libc::SCHED_OTHER);
        assert_eq!(actual_nice, expected_worker_nice);
        assert_eq!(
            outcome,
            DemotionOutcome::Demoted {
                nice: expected_worker_nice,
                reset_from_realtime: false,
            }
        );
        assert_eq!(current_thread_nice(), Some(parent_nice_before));
    }

    #[test]
    fn a_rest_is_repeated_until_the_thread_is_seen_to_have_slept() {
        let slept = std::cell::Cell::new(7);
        let mut tried = Vec::new();
        assert!(rest_with(
            || Some(slept.get()),
            |nanos| {
                tried.push(nanos);
                if tried.len() == 2 {
                    slept.set(8);
                }
            }
        ));
        assert_eq!(tried, [REST_NANOS, 2 * REST_NANOS]);

        let mut tries = 0;
        assert!(!rest_with(|| Some(7), |_| tries += 1));
        assert_eq!(tries, REST_TRIES);
        assert!(!rest_with(|| None, |_| ()));
    }

    #[test]
    fn voluntary_switches_reads_the_calling_threads_own_count() {
        let proc_count = || {
            fs::read_to_string("/proc/thread-self/status")
                .expect("read thread status")
                .lines()
                .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
                .and_then(|value| value.trim().parse::<u64>().ok())
                .expect("voluntary switch count")
        };
        let before = proc_count();
        let read = voluntary_switches().expect("read voluntary switches");
        assert!((before..=proc_count()).contains(&read));
    }

    #[test]
    fn rttime_soft_limit_sits_below_the_hard_limit() {
        for hard in [TARGET_RTTIME_US, 150_000, 2] {
            let limit = rttime_rlimit(hard);
            assert_eq!(limit.rlim_max, hard);
            assert!(0 < limit.rlim_cur && limit.rlim_cur < limit.rlim_max);
        }
        assert_eq!(rttime_rlimit(TARGET_RTTIME_US).rlim_cur, 100_000);
    }

    /// Serializes tests of the process-wide handler, its state and limits.
    static HANDLER_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(super) fn handler_test() -> std::sync::MutexGuard<'static, ()> {
        HANDLER_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn rttime_limit() -> libc::rlimit {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a writable `rlimit` for the duration of the call.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_RTTIME, &raw mut limit) },
            0
        );
        limit
    }

    /// No unprivileged process can make the kernel raise the soft limit past
    /// the hard one, so the raised limit is stood in for by the highest an
    /// ordinary process may set.
    #[test]
    fn sigxcpu_puts_the_soft_limit_back_to_half_the_hard_limit() {
        let _guard = handler_test();
        let hard = rttime_limit().rlim_max.min(TARGET_RTTIME_US);
        let raised = libc::rlimit {
            rlim_cur: hard,
            rlim_max: hard,
        };
        // SAFETY: `raised` is an initialized `rlimit`.
        assert_eq!(
            unsafe { libc::setrlimit(libc::RLIMIT_RTTIME, &raw const raised) },
            0
        );
        assert!(install_sigxcpu_handler());
        // SAFETY: `raise` signals the calling thread; its unblocked handler
        // runs before `raise` returns.
        assert_eq!(unsafe { libc::raise(libc::SIGXCPU) }, 0);
        let restored = rttime_limit();
        assert_eq!(restored.rlim_cur, hard / 2);
        assert_eq!(restored.rlim_max, hard);
        assert!(take_runaway_demotion());
        RUNAWAY_STATE.store(RUNAWAY_NONE, Ordering::Release);
    }

    #[test]
    fn sigxcpu_demotes_every_recorded_thread_and_reports_once() {
        let _guard = handler_test();
        let (ready_sender, ready) = mpsc::channel();
        let (release, release_receiver) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            // `SCHED_BATCH | SCHED_RESET_ON_FORK` stands in for `rtkit`'s `SCHED_RR |
            // SCHED_RESET_ON_FORK`: an unprivileged thread can enter it, and the kernel refuses to
            // clear the flag without privilege identically.
            let param = libc::sched_param { sched_priority: 0 };
            // SAFETY: `param` is a valid `sched_param` for a fair policy.
            let entered = unsafe {
                libc::sched_setscheduler(
                    0,
                    libc::SCHED_BATCH | libc::SCHED_RESET_ON_FORK,
                    &raw const param,
                )
            };
            assert_eq!(entered, 0, "enter SCHED_BATCH");
            let tid = libc::pid_t::try_from(current_tid()).expect("thread id");
            let nice = current_thread_nice().expect("read worker nice");
            ready_sender.send((tid, nice)).expect("report worker");
            release_receiver.recv().expect("release worker");
        });
        let (tid, nice) = ready.recv().expect("worker ready");
        let slot = record_realtime_thread(tid).expect("free realtime slot");
        assert!(install_sigxcpu_handler());
        assert!(!take_runaway_demotion());

        // SAFETY: `raise` signals the calling thread; its unblocked handler
        // runs before `raise` returns.
        assert_eq!(unsafe { libc::raise(libc::SIGXCPU) }, 0);

        // SAFETY: `sched_getscheduler` takes only the thread id.
        let policy = unsafe { libc::sched_getscheduler(tid) };
        assert_eq!(policy & !libc::SCHED_RESET_ON_FORK, libc::SCHED_OTHER);
        assert_ne!(policy & libc::SCHED_RESET_ON_FORK, 0);
        let stat = fs::read_to_string(format!("/proc/self/task/{tid}/stat")).expect("worker stat");
        assert_eq!(parse_stat_nice(&stat), Some(nice));
        assert!(take_runaway_demotion());
        assert!(!take_runaway_demotion());

        slot.store(0, Ordering::Release);
        RUNAWAY_STATE.store(RUNAWAY_NONE, Ordering::Release);
        release.send(()).expect("release worker");
        worker.join().expect("worker join");
    }

    #[test]
    fn parse_stat_nice_handles_parentheses_in_thread_name() {
        let sample = "1234 (shader (comp)) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 30 10 1 0 555 0 0\n";
        assert_eq!(parse_stat_nice(sample), Some(10));
        let neg = "1234 (seeddesk-input) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 10 -10 1 0 555 0 0\n";
        assert_eq!(parse_stat_nice(neg), Some(-10));
    }
}

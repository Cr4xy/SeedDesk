//! The one clock every SeedDesk process reads time from.
//!
//! The broker, the desktop generation and the Mutator read time here and
//! nowhere else, and every reading names what it is for. That choice is the
//! whole API, because a test harness has to treat each kind differently:
//!
//! - **Behaviour time** ([`behaviour`]) is the monotonic "now" a product
//!   timer or an interaction is measured against: a display lease, a control
//!   that stays inactive for half a second, a double press, a wake-up the
//!   desktop asked for, an expiry, a retry.
//! - **Wall time** ([`wall`], [`local_time`]) is the time of day: the bar
//!   clock, the lock screen's cards, how old a warning or a weather reading
//!   is, a schedule, a timestamp the product later decides on or shows.
//! - **A watchdog** ([`Watchdog`]) is a deadline guarding against a real
//!   process or peer that does not answer: the generation's response
//!   deadline, a process asked to stop, a D-Bus name, a handshake, a
//!   transfer, a host operation.
//! - **Measurement** ([`measurement`]) is real elapsed time that is only ever
//!   reported: a performance span, frame and stall statistics, an operation
//!   record. It never decides what the product does.
//!
//! A production process reads the machine's clocks for all four and nothing
//! else; this module adds nothing to that path but the choice of kind.
//!
//! # Under the harness
//!
//! A headless test (the headless session and the headless Mutator window)
//! replaces time for every process of the session at once. Only a test or
//! fault-injection build carries that replacement (`harness-clock`), and only
//! a process that installed it or was started with `SEEDDESK_HARNESS_CLOCK`
//! naming its clock file reads it; the broker starts its generation with a
//! cleared environment, so no production session ever does. Under it:
//!
//! - behaviour time stands still until the test calls `advance`, and then
//!   every process of the session — the broker, the generation, the Mutator
//!   window, its chat hosts — sees the same time pass;
//! - wall time is fixed: it starts at [`HARNESS_WALL_START`]
//!   (`2026-01-01 12:00:00`) in UTC, whatever the machine's clock and time zone say,
//!   or wherever the test sets its start ([`harness::HarnessClock::set_wall_start`]),
//!   and moves only with behaviour time. Local time is in UTC too, unless the
//!   test gives the session a zone of its own
//!   ([`harness::HarnessClock::set_utc_offset`]), which every process of the
//!   session then converts local time in, as a machine's processes all follow
//!   its one zone;
//! - a watchdog is switched off. It never fires: not when real time passes,
//!   because a real peer answers in real time and a starved machine is not a
//!   peer that stopped answering, and not when the test advances mocked time,
//!   because moving the session's clock must never fire every pending
//!   watchdog on a real process that is answering. The test's own real-time
//!   hang guard ends a test whose peer never answers, and every watchdog read
//!   while switched off is recorded so that guard can say which one it was
//!   ([`harness::watchdog_report`]). A test about one watchdog opts that one
//!   into mocked time ([`harness::HarnessClock::opt_in_watchdog`]) and gives
//!   it a peer that never answers;
//! - measurement reads a frozen clock, so every span is zero, unless the
//!   test opts into real time ([`harness::HarnessClock::measure_real_time`]).
//!
//! # The test clock
//!
//! Every build also carries the test clock ([`held`]): a test guest's root
//! switches it on with two keys only root has (a kernel command line word and
//! a root-owned file), and it then holds the named watchdogs that decide a
//! login, so a starved guest never ends a login on its own. It reads no
//! environment and never touches the harness clock above, which stays in test
//! builds alone.
//!
//! # Time this module cannot reach
//!
//! Event-loop timers, kernel waits with a timeout, `thread::sleep`, and the
//! clocks third-party code and external programs read keep counting real
//! time. None of them may decide an outcome under the harness: a loop timer
//! for a behaviour deadline is armed only where [`behaviour_is_real`] says the
//! loop's timers measure behaviour time, and a wait with a timeout only ends a
//! wait early — what it waited for is decided on this clock. An absolute
//! kernel wait (a DRM syncobj wait, whose deadline is on the kernel's own
//! clock) runs only through [`with_kernel_deadlines`]. The kernel's clock is
//! private to this module; a deadline on it reaches the caller only as the
//! argument of the one system call; and only the helper treats the timeouts
//! that call reports as a reason to look again. The caller's `wait` must
//! return that call's own result unchanged and must not keep or return the
//! deadline. The types do not enforce that — review does — and
//! `wait_explicit_acquire` is the one caller. `docs/agents/reference/TESTING.md`
//! lists every such source.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod held;

/// Where wall time starts under the harness: `2026-01-01 12:00:00 UTC`.
pub const HARNESS_WALL_START: Duration = Duration::from_secs(1_767_268_800);

/// The variable naming the harness's clock file to a process of a headless
/// session. Only a test or fault-injection build reads it.
pub const HARNESS_CLOCK_VARIABLE: &str = "SEEDDESK_HARNESS_CLOCK";

// ---------------------------------------------------------------------------
// The machine's clocks. These are the only reads of real time in SeedDesk's
// broker, desktop generation and Mutator; Clippy refuses every other.
// ---------------------------------------------------------------------------

#[allow(clippy::disallowed_methods)] // The one real monotonic reading.
#[inline]
fn real_instant() -> Instant {
    Instant::now()
}

#[allow(clippy::disallowed_methods)] // The one real wall-clock reading.
#[inline]
fn real_wall() -> SystemTime {
    SystemTime::now()
}

#[allow(clippy::disallowed_methods)] // The one raw reading of a kernel clock.
fn real_raw(clock: libc::clockid_t) -> Option<Duration> {
    let mut reading = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `reading` is a writable timespec and every clock this module
    // names exists on Linux.
    if unsafe { libc::clock_gettime(clock, &raw mut reading) } != 0 {
        return None;
    }
    Some(Duration::new(
        u64::try_from(reading.tv_sec).ok()?,
        u32::try_from(reading.tv_nsec).ok()?,
    ))
}

/// Kernel `CLOCK_MONOTONIC` solely for individual kernel wait deadlines in `with_kernel_deadlines`;
/// never mocked under the harness. May only end a single wait early to recheck—never decides event
/// outcomes or overall deadlines.
fn kernel_wait_monotonic() -> Option<Duration> {
    real_raw(libc::CLOCK_MONOTONIC)
}

/// The shortest step between kernel deadlines, in every build: a step of zero
/// would have every wait end at once and the loop spin.
const MIN_KERNEL_STEP: Duration = Duration::from_millis(1);

/// Opaque `CLOCK_MONOTONIC` deadline for one `with_kernel_deadlines` wait, intentionally lacking
/// comparison and `Debug`. Nothing in the type stops leaking `syscall_nanos()`, so callers must
/// pass it straight to the syscall.
#[derive(Clone, Copy)]
pub struct KernelDeadline(Duration);

impl KernelDeadline {
    /// The deadline as the signed nanoseconds a DRM syncobj wait takes.
    pub fn syscall_nanos(self) -> i64 {
        i64::try_from(self.0.as_nanos()).unwrap_or(i64::MAX)
    }
}

impl std::fmt::Debug for KernelDeadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KernelDeadline(..)")
    }
}

/// True only when raw OS errnos (`ETIME`/`ETIMEDOUT`/`EINTR`) say a wait timed out or was
/// interrupted. Errors without an OS errno represent the event's own answer regardless of
/// `ErrorKind`.
fn kernel_wait_ended_early(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ETIME | libc::ETIMEDOUT | libc::EINTR)
    )
}

/// wait must return the syscall result unchanged without keeping or returning the deadline.
pub fn with_kernel_deadlines<T>(
    step: Duration,
    proceed: impl FnMut() -> bool,
    wait: impl FnMut(KernelDeadline) -> std::io::Result<T>,
) -> Option<std::io::Result<T>> {
    kernel_deadlines(kernel_wait_monotonic, step, proceed, wait)
}

/// [`with_kernel_deadlines`] on a stand-in for the kernel's clock: a
/// deterministic test substitutes the kernel wait and its clock together.
#[cfg(any(test, feature = "harness-clock"))]
pub fn with_kernel_deadlines_on<T>(
    mut clock: impl FnMut() -> Duration,
    step: Duration,
    proceed: impl FnMut() -> bool,
    wait: impl FnMut(KernelDeadline) -> std::io::Result<T>,
) -> Option<std::io::Result<T>> {
    kernel_deadlines(|| Some(clock()), step, proceed, wait)
}

fn kernel_deadlines<T>(
    mut clock: impl FnMut() -> Option<Duration>,
    step: Duration,
    mut proceed: impl FnMut() -> bool,
    mut wait: impl FnMut(KernelDeadline) -> std::io::Result<T>,
) -> Option<std::io::Result<T>> {
    let step = step.max(MIN_KERNEL_STEP);
    loop {
        if !proceed() {
            return None;
        }
        let Some(now) = clock() else {
            return Some(Err(std::io::Error::other(
                "the kernel's monotonic clock cannot be read",
            )));
        };
        match wait(KernelDeadline(now.saturating_add(step))) {
            Err(error) if kernel_wait_ended_early(&error) => {}
            answer => return Some(answer),
        }
    }
}

/// Behaviour time: the monotonic "now" a product timer or an interaction is
/// measured against. Mocked under the harness.
#[inline]
pub fn behaviour() -> Instant {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        return clock.behaviour();
    }
    real_instant()
}

#[inline]
pub fn behaviour_since(earlier: Instant) -> Duration {
    behaviour().saturating_duration_since(earlier)
}

/// Behaviour time as `CLOCK_MONOTONIC` counts it, for a reading that crosses
/// a process boundary: every process of one boot, and every process of one
/// harness session, agrees on it.
pub fn behaviour_monotonic() -> Duration {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        return clock.behaviour_monotonic();
    }
    real_raw(libc::CLOCK_MONOTONIC).unwrap_or_default()
}

/// Monotonic time for timed background drawing: matches `behaviour_monotonic` in production, but
/// uses session-relative elapsed time under the harness so repeated recordings don't vary with
/// machine uptime.
pub fn drawing_monotonic() -> Duration {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        return clock
            .behaviour_monotonic()
            .saturating_sub(clock.frozen_monotonic());
    }
    behaviour_monotonic()
}

/// Brackets CLOCK_BOOTTIME between two CLOCK_MONOTONIC reads so preemption between reads never
/// looks like sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slept {
    at_least: Duration,
    at_most: Duration,
}

impl Slept {
    /// Whether the machine certainly slept between `earlier` and this
    /// reading, and for at least how long.
    pub fn since(self, earlier: Slept) -> Option<Duration> {
        self.at_least
            .checked_sub(earlier.at_most)
            .filter(|slept| !slept.is_zero())
    }
}

/// Time the machine slept since boot (`Slept`), allowing loops to detect suspend between wakes
/// independently; returns `HarnessClock::sleep` under the harness or `None` if unreadable.
pub fn slept() -> Option<Slept> {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        let slept = clock.slept();
        return Some(Slept {
            at_least: slept,
            at_most: slept,
        });
    }
    let before = real_raw(libc::CLOCK_MONOTONIC)?;
    let boottime = real_raw(libc::CLOCK_BOOTTIME)?;
    let after = real_raw(libc::CLOCK_MONOTONIC)?;
    Some(Slept {
        at_least: boottime.saturating_sub(after),
        at_most: boottime.saturating_sub(before),
    })
}

/// Whether `behaviour()` tracks real time. Under the harness it stands still while event-loop
/// timers still count real time, so behaviour deadlines must check `behaviour()` rather than arming
/// loop timers.
pub fn behaviour_is_real() -> bool {
    #[cfg(any(test, feature = "harness-clock"))]
    {
        harness::current().is_none()
    }
    #[cfg(not(any(test, feature = "harness-clock")))]
    {
        true
    }
}

/// Wall time: the time of day. Under the harness it starts at
/// [`HARNESS_WALL_START`], or where the test set its start, and moves only
/// with behaviour time.
#[inline]
pub fn wall() -> SystemTime {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        return clock.wall();
    }
    real_wall()
}

pub fn wall_since_epoch() -> Duration {
    wall().duration_since(UNIX_EPOCH).unwrap_or_default()
}

pub fn wall_unix_millis() -> u64 {
    u64::try_from(wall_since_epoch().as_millis()).unwrap_or(u64::MAX)
}

// libc omits tzset for this target; POSIX requires it before localtime_r and mktime.
extern "C" {
    fn tzset();
}

/// Breaks `seconds` into civil local time via `localtime_r`, reloading the host timezone on every
/// call so runtime TZ changes apply. Under the harness, uses the harness's own zone (UTC by
/// default).
pub fn local_time(seconds: libc::time_t) -> Option<libc::tm> {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        return zoned_time(seconds, clock.utc_offset());
    }
    // SAFETY: tzset only reloads the C library's zone state.
    unsafe { tzset() };
    // SAFETY: `tm` is plain data the call fills in.
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    #[allow(clippy::disallowed_methods)] // The one conversion into the machine's zone.
    // SAFETY: both pointers name live values of the right types.
    let converted = unsafe { libc::localtime_r(&raw const seconds, &raw mut tm) };
    (!converted.is_null()).then_some(tm)
}

/// The seconds since the epoch at which the civil local time `tm` falls, as
/// `mktime` resolves it (`tm_isdst = -1` asks which offset was in force), or
/// `None` when it cannot. Under the harness the zone is the harness's own.
pub fn local_time_to_epoch(tm: &libc::tm) -> Option<libc::time_t> {
    let mut broken_down = *tm;
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        // SAFETY: `broken_down` is a valid broken-down time; timegm reads
        // and normalises it and consults no zone.
        let seconds = unsafe { libc::timegm(&raw mut broken_down) };
        return (seconds != -1)
            .then(|| seconds.checked_sub(libc::time_t::from(clock.utc_offset())))
            .flatten();
    }
    // SAFETY: tzset only reloads the C library's zone state.
    unsafe { tzset() };
    #[allow(clippy::disallowed_methods)] // The one conversion out of the machine's zone.
    // SAFETY: `broken_down` is a valid broken-down time mktime may normalise.
    let seconds = unsafe { libc::mktime(&raw mut broken_down) };
    (seconds != -1).then_some(seconds)
}

/// The breakdown of `seconds` in the harness's zone, a fixed `offset` east
/// of UTC: UTC itself unless the test set another.
#[cfg(any(test, feature = "harness-clock"))]
fn zoned_time(seconds: libc::time_t, offset: i32) -> Option<libc::tm> {
    let shifted = seconds.checked_add(libc::time_t::from(offset))?;
    // SAFETY: `tm` is plain data the call fills in.
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    // SAFETY: both pointers name live values of the right types; gmtime_r
    // consults no zone.
    let converted = unsafe { libc::gmtime_r(&raw const shifted, &raw mut tm) };
    if converted.is_null() {
        return None;
    }
    tm.tm_gmtoff = libc::c_long::from(offset);
    tm.tm_zone = zone_name(offset).as_ptr();
    Some(tm)
}

/// The abbreviation a fixed zone `offset` seconds east of UTC is called by,
/// kept for the life of the process as the C library keeps a zone's names.
#[cfg(any(test, feature = "harness-clock"))]
fn zone_name(offset: i32) -> &'static std::ffi::CStr {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, PoisonError};
    static NAMES: OnceLock<Mutex<HashMap<i32, &'static std::ffi::CStr>>> = OnceLock::new();
    if offset == 0 {
        return c"UTC";
    }
    let mut names = NAMES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    names.entry(offset).or_insert_with(|| {
        let sign = if offset < 0 { '-' } else { '+' };
        let minutes = offset.unsigned_abs() / 60;
        let name = format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60);
        Box::leak(
            std::ffi::CString::new(name)
                .expect("a zone name has no NUL")
                .into_boxed_c_str(),
        )
    })
}

/// Real-peer timeout clock: monotonic in prod unless held by root's test clock (`held`;
/// `wall`/`monotonic` are never held). Frozen under the harness (recording reads for hang guards)
/// unless a test opts the watchdog into mocked time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Watchdog {
    name: &'static str,
}

impl Watchdog {
    /// A watchdog called `name`: a short dotted identifier saying whose
    /// answer it waits for, unique across SeedDesk.
    pub const fn named(name: &'static str) -> Self {
        Self { name }
    }

    pub const fn name(self) -> &'static str {
        self.name
    }

    #[inline]
    pub fn now(self) -> Instant {
        if let Some(held) = held::now(self.name) {
            return held;
        }
        #[cfg(any(test, feature = "harness-clock"))]
        if let Some(clock) = harness::current() {
            return clock.watchdog(self);
        }
        real_instant()
    }

    pub fn deadline(self, after: Duration) -> Instant {
        #[cfg(any(test, feature = "harness-clock"))]
        patience::record(self, after);
        self.now() + after
    }

    pub fn since(self, earlier: Instant) -> Duration {
        self.now().saturating_duration_since(earlier)
    }

    pub fn remaining(self, deadline: Instant) -> Duration {
        deadline.saturating_duration_since(self.now())
    }

    pub fn expired(self, deadline: Instant) -> bool {
        self.now() >= deadline
    }

    pub fn until(self, deadline: Instant) -> Until {
        Until::new(Reading::Watchdog(self), deadline)
    }

    pub fn within(self, after: Duration) -> Until {
        self.until(self.deadline(after))
    }

    /// Wall-clock epoch for cross-process wire-format deadlines; processes reading the same
    /// watchdog share its frozen state under the harness.
    pub fn wall(self) -> SystemTime {
        #[cfg(any(test, feature = "harness-clock"))]
        if let Some(clock) = harness::current() {
            return clock.watchdog_wall(self);
        }
        real_wall()
    }

    pub fn wall_unix_millis(self) -> u64 {
        u64::try_from(
            self.wall()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    }

    /// This watchdog's clock as `CLOCK_MONOTONIC` counts it, for a deadline
    /// that crosses a process boundary.
    pub fn monotonic(self) -> Duration {
        #[cfg(any(test, feature = "harness-clock"))]
        if let Some(clock) = harness::current() {
            return clock.watchdog_monotonic(self);
        }
        real_raw(libc::CLOCK_MONOTONIC).unwrap_or_default()
    }
}

/// Records `after` durations passed to `Watchdog::deadline`/`within` on the test's thread
/// (test/fault-injection builds only), letting tests verify peer timeout budgets immediately
/// without waiting them out.
#[cfg(any(test, feature = "harness-clock"))]
pub mod patience {
    use super::Watchdog;
    use std::cell::RefCell;
    use std::time::Duration;

    thread_local! {
        static OBSERVED: RefCell<Option<Vec<(&'static str, Duration)>>> = const { RefCell::new(None) };
    }

    pub(super) fn record(watchdog: Watchdog, after: Duration) {
        OBSERVED.with(|observed| {
            if let Some(observed) = observed.borrow_mut().as_mut() {
                observed.push((watchdog.name(), after));
            }
        });
    }

    #[must_use = "the observation ends when it is dropped"]
    pub struct Observed {
        _not_send: std::marker::PhantomData<*const ()>,
    }

    pub fn observe() -> Observed {
        OBSERVED.with(|observed| *observed.borrow_mut() = Some(Vec::new()));
        Observed {
            _not_send: std::marker::PhantomData,
        }
    }

    impl Observed {
        pub fn given(&self, watchdog: Watchdog) -> Vec<Duration> {
            OBSERVED.with(|observed| {
                observed
                    .borrow()
                    .iter()
                    .flatten()
                    .filter(|(name, _)| *name == watchdog.name())
                    .map(|(_, after)| *after)
                    .collect()
            })
        }
    }

    impl Drop for Observed {
        fn drop(&mut self) {
            OBSERVED.with(|observed| *observed.borrow_mut() = None);
        }
    }
}

/// Named product timer on behaviour time (e.g. backoff/cadence). Under the harness, bounded waits
/// record each look under its name so `HarnessClock::still_waiting_on` can verify it without
/// waiting real time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Timer {
    name: &'static str,
}

impl Timer {
    /// A timer called `name`: a short dotted identifier saying what it
    /// times, unique across SeedDesk.
    pub const fn named(name: &'static str) -> Self {
        Self { name }
    }

    pub const fn name(self) -> &'static str {
        self.name
    }

    pub fn until(self, deadline: Instant) -> Until {
        Until::new(Reading::Timer(self), deadline)
    }
}

/// `seeddesk_wait` bound on a watchdog or behaviour deadline; expiration checks the deadline's own
/// clock. Under the harness, watches the session clock file so descriptor waits wake immediately
/// when a test advances time or opts in a watchdog.
#[derive(Debug)]
pub struct Until {
    reading: Reading,
    deadline: Instant,
    moved: Option<std::sync::Arc<seeddesk_wait::Wake>>,
    /// The held clock's last reading, to tell a clock that stands still.
    held_at: std::sync::Mutex<Option<Instant>>,
}

/// How long a wait whose held clock stands still sleeps before it looks
/// again, unless a move wakes it first: a real cadence, never a near-spin
/// on what is left.
const STANDING_LOOK: Duration = Duration::from_secs(1);

/// The time a wait may still last before `deadline` at `now`: none once it
/// is reached, even exactly; at least [`STANDING_LOOK`] while a held clock
/// `stood` since the last look.
fn standing_remaining(deadline: Instant, now: Instant, stood: bool) -> Option<Duration> {
    let remaining = deadline
        .checked_duration_since(now)
        .filter(|remaining| !remaining.is_zero())?;
    Some(if stood {
        remaining.max(STANDING_LOOK)
    } else {
        remaining
    })
}

#[derive(Clone, Copy, Debug)]
enum Reading {
    Behaviour,
    Timer(Timer),
    Watchdog(Watchdog),
    Measurement,
}

impl Until {
    fn new(reading: Reading, deadline: Instant) -> Self {
        // A wait on a watchdog the test clock may hold looks again the moment
        // root's clock file changes.
        let moved = harness_moves().or_else(|| match reading {
            Reading::Watchdog(_) => held::moves(),
            _ => None,
        });
        Self {
            reading,
            deadline,
            moved,
            held_at: std::sync::Mutex::new(None),
        }
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }
}

fn harness_moves() -> Option<std::sync::Arc<seeddesk_wait::Wake>> {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        return clock.moves();
    }
    None
}

impl seeddesk_wait::Bound for Until {
    fn remaining(&self) -> Option<Duration> {
        let now = match self.reading {
            Reading::Behaviour => behaviour(),
            Reading::Timer(_timer) => {
                #[cfg(any(test, feature = "harness-clock"))]
                if let Some(clock) = harness::current() {
                    clock.record_timer(_timer);
                }
                behaviour()
            }
            Reading::Watchdog(watchdog) => {
                if let Some(held) = held::now(watchdog.name()) {
                    let stood = self
                        .held_at
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .replace(held)
                        == Some(held);
                    return standing_remaining(self.deadline, held, stood);
                }
                watchdog.now()
            }
            Reading::Measurement => measurement(),
        };
        standing_remaining(self.deadline, now, false)
    }

    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
        self.moved.as_deref()
    }
}

pub fn behaviour_until(deadline: Instant) -> Until {
    Until::new(Reading::Behaviour, deadline)
}

/// A wait's bound until `deadline`, a [`measurement`] reading: for the cadence
/// of something that is only ever reported, which a frozen measurement clock
/// under the harness simply never reaches.
pub fn measurement_until(deadline: Instant) -> Until {
    Until::new(Reading::Measurement, deadline)
}

/// Measurement time: real elapsed time that is only ever reported. Frozen
/// under the harness unless the test opts into real time.
#[inline]
pub fn measurement() -> Instant {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        if !clock.measures_real_time() {
            return clock.frozen_instant();
        }
    }
    real_instant()
}

#[inline]
pub fn measured_since(earlier: Instant) -> Duration {
    measurement().saturating_duration_since(earlier)
}

/// Measurement time as `CLOCK_MONOTONIC` counts it, for a record that
/// crosses a process boundary.
pub fn measurement_monotonic() -> Duration {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        if !clock.measures_real_time() {
            return clock.frozen_monotonic();
        }
    }
    real_raw(libc::CLOCK_MONOTONIC).unwrap_or_default()
}

/// Wall time for a measurement record: when a sample was taken, which only a
/// person reading the record uses. Frozen at the start of wall time under the
/// harness unless the test opts into real time.
pub fn measurement_wall() -> SystemTime {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        if !clock.measures_real_time() {
            return clock.wall_start();
        }
    }
    real_wall()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuClock {
    Thread,
    Process,
}

/// CPU time spent so far, for a measurement. Zero under the harness unless
/// the test opts into real time; `None` if the kernel cannot say.
pub fn measurement_cpu(clock: CpuClock) -> Option<Duration> {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(harness) = harness::current() {
        if !harness.measures_real_time() {
            return Some(Duration::ZERO);
        }
    }
    real_raw(match clock {
        CpuClock::Thread => libc::CLOCK_THREAD_CPUTIME_ID,
        CpuClock::Process => libc::CLOCK_PROCESS_CPUTIME_ID,
    })
}

/// Freezes harness clock reads between `refresh_pinned_reading` calls (no-op outside harness), so a
/// generation process answers each request at a single deterministic instant.
pub fn pin_readings() {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        clock.pin();
    }
}

pub fn refresh_pinned_reading() {
    #[cfg(any(test, feature = "harness-clock"))]
    if let Some(clock) = harness::current() {
        clock.refresh();
    }
}

/// Shared single-file mocked clock for a headless session (owner-written, read by all session
/// processes). Every value is paired with its bitwise complement so readers racing a write detect
/// torn data and retry.
#[cfg(any(test, feature = "harness-clock"))]
pub mod harness {
    use super::{real_instant, real_raw, real_wall, Watchdog, HARNESS_WALL_START};
    use std::collections::HashMap;
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const MAGIC: u64 = u64::from_le_bytes(*b"SDCLOCK5");
    const HEADER_WORDS: usize = 16;
    const HEADER_BYTES: usize = HEADER_WORDS * 8;
    const MEASURE_REAL_TIME: u64 = 1;
    /// How long after its last read a switched-off watchdog still counts as
    /// being waited on when a hang guard reports.
    const STILL_WAITING: Duration = Duration::from_secs(10);
    /// How often one process records the same switched-off watchdog again.
    const RECORD_INTERVAL: Duration = Duration::from_secs(1);
    /// Real-time limit (30s) for retrying a half-written header, since this clock cannot time its
    /// own reads; only expires if the writer never resumes.
    const TORN_HEADER_PATIENCE: Duration = Duration::from_secs(30);

    /// Notified whenever a read begins waiting for a half-written header, so
    /// a test can finish the write at exactly that moment.
    #[cfg(test)]
    static TORN_HEADER_AWAITED: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Header {
        origin: Duration,
        advanced: Duration,
        flags: u64,
        opt_in_revision: u64,
        /// The session's time zone, as seconds east of UTC.
        utc_offset: i32,
        /// How many times the owner changed the clock: every watchdog read
        /// is recorded with the revision it saw.
        revision: u64,
        /// Where wall time starts, as time since the Unix epoch: wall time
        /// is this plus `advanced`.
        wall_start: Duration,
        slept: Duration,
    }

    impl Header {
        fn encode(self) -> [u8; HEADER_BYTES] {
            let advanced = duration_nanos(self.advanced);
            // The offset's two's-complement bits, widened so its complement
            // is a word like every other value's.
            let offset = u64::from(u32::from_le_bytes(self.utc_offset.to_le_bytes()));
            let wall_start = duration_nanos(self.wall_start);
            let slept = duration_nanos(self.slept);
            let words = [
                MAGIC,
                duration_nanos(self.origin),
                advanced,
                !advanced,
                self.flags,
                !self.flags,
                self.opt_in_revision,
                !self.opt_in_revision,
                offset,
                !offset,
                self.revision,
                !self.revision,
                wall_start,
                !wall_start,
                slept,
                !slept,
            ];
            let mut bytes = [0_u8; HEADER_BYTES];
            for (chunk, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
                *chunk = word.to_le_bytes();
            }
            bytes
        }

        fn decode(bytes: &[u8; HEADER_BYTES]) -> Option<Self> {
            let mut words = [0_u64; HEADER_WORDS];
            for (word, chunk) in words.iter_mut().zip(bytes.as_chunks::<8>().0) {
                *word = u64::from_le_bytes(*chunk);
            }
            let utc_offset = i32::from_le_bytes(u32::try_from(words[8]).ok()?.to_le_bytes());
            (words[0] == MAGIC
                && words[2] == !words[3]
                && words[4] == !words[5]
                && words[6] == !words[7]
                && words[8] == !words[9]
                && words[10] == !words[11]
                && words[12] == !words[13]
                && words[14] == !words[15])
                .then(|| Self {
                    origin: Duration::from_nanos(words[1]),
                    advanced: Duration::from_nanos(words[2]),
                    flags: words[4],
                    opt_in_revision: words[6],
                    utc_offset,
                    revision: words[10],
                    wall_start: Duration::from_nanos(words[12]),
                    slept: Duration::from_nanos(words[14]),
                })
        }
    }

    fn duration_nanos(duration: Duration) -> u64 {
        u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
    }

    pub(super) struct SharedClock {
        path: PathBuf,
        file: File,
        /// This process's `Instant` and `CLOCK_MONOTONIC` read back to back,
        /// which is how a mocked monotonic reading becomes an `Instant`.
        anchor: (Instant, Duration),
        pinned: Mutex<Option<Header>>,
        opted_in: Mutex<(u64, Vec<String>)>,
        /// When and at which clock revision this process last recorded
        /// reading each watchdog.
        recorded: Mutex<HashMap<&'static str, (Instant, u64)>>,
        /// The thread that writes those records down, so a thread reading a
        /// watchdog never touches the filesystem itself.
        records: Option<std::sync::mpsc::Sender<String>>,
        owner: Option<Mutex<Header>>,
        /// Every wait bounded on this clock, woken when the clock file
        /// changes; started by the first such wait.
        moves: OnceLock<Option<std::sync::Arc<seeddesk_wait::Signal>>>,
    }

    static INSTALLED: OnceLock<SharedClock> = OnceLock::new();
    static FROM_ENVIRONMENT: OnceLock<Option<SharedClock>> = OnceLock::new();

    #[inline]
    pub(super) fn current() -> Option<&'static SharedClock> {
        if let Some(clock) = INSTALLED.get() {
            return Some(clock);
        }
        FROM_ENVIRONMENT
            .get_or_init(|| {
                let path = std::env::var_os(super::HARNESS_CLOCK_VARIABLE)?;
                match SharedClock::open(PathBuf::from(path), None) {
                    Ok(clock) => {
                        link_toolkit();
                        Some(clock)
                    }
                    Err(error) => {
                        // A harness that named a clock this process cannot
                        // read is a broken test setup; running on real time
                        // instead would make its timing assertions lie.
                        eprintln!("harness_clock_unreadable error={error}");
                        std::process::exit(2);
                    }
                }
            })
            .as_ref()
    }

    /// Hands the shared toolkit this clock, so its settling guard and phase
    /// spans run on the harness's time too. Outside the harness the toolkit
    /// reads the same machine clock this module does.
    fn link_toolkit() {
        seeddesk_ui_contract::clock::install(seeddesk_ui_contract::clock::Source {
            behaviour: super::behaviour,
            measurement: super::measurement,
            measurement_wall: super::measurement_wall,
        });
    }

    fn anchor() -> (Instant, Duration) {
        let instant = real_instant();
        let raw = real_raw(libc::CLOCK_MONOTONIC).unwrap_or_default();
        (instant, raw)
    }

    impl SharedClock {
        fn open(path: PathBuf, owner: Option<Header>) -> std::io::Result<Self> {
            let file = File::open(&path)?;
            let records = start_recorder(waited_path(&path));
            let clock = Self {
                path,
                file,
                anchor: anchor(),
                pinned: Mutex::new(None),
                opted_in: Mutex::new((0, Vec::new())),
                recorded: Mutex::new(HashMap::new()),
                records,
                owner: owner.map(Mutex::new),
                moves: OnceLock::new(),
            };
            clock.read_file()?;
            Ok(clock)
        }

        /// Returns a wake triggered on any clock-file change (via one watcher thread per process);
        /// `None` if watching fails, leaving waits to their own timeouts.
        pub(super) fn moves(&self) -> Option<std::sync::Arc<seeddesk_wait::Wake>> {
            self.moves
                .get_or_init(|| {
                    let changes = seeddesk_wait::Changes::of(&self.path).ok()?;
                    let moves = std::sync::Arc::new(seeddesk_wait::Signal::new());
                    let announcing = std::sync::Arc::clone(&moves);
                    std::thread::Builder::new()
                        .name("harness-clock-moves".to_owned())
                        .spawn(move || {
                            while changes.wait(&seeddesk_wait::Forever).is_ok() {
                                announcing.notify();
                            }
                        })
                        .ok()?;
                    Some(moves)
                })
                .as_ref()?
                .subscribe()
                .ok()
        }

        fn read_file(&self) -> std::io::Result<Header> {
            let mut bytes = [0_u8; HEADER_BYTES];
            self.file.read_exact_at(&mut bytes, 0)?;
            if let Some(header) = Header::decode(&bytes) {
                return Ok(header);
            }
            // Watch the file before re-reading so a write finishing before the watch starts is
            // never missed.
            let changes = seeddesk_wait::Changes::of(&self.path)?;
            let deadline = real_instant() + TORN_HEADER_PATIENCE;
            loop {
                self.file.read_exact_at(&mut bytes, 0)?;
                if let Some(header) = Header::decode(&bytes) {
                    return Ok(header);
                }
                #[cfg(test)]
                TORN_HEADER_AWAITED.notify();
                let remaining = deadline.saturating_duration_since(real_instant());
                if remaining.is_zero() || !changes.wait(&seeddesk_wait::Once::after(remaining))? {
                    return Err(std::io::Error::other(format!(
                        "the harness clock {} holds no whole reading",
                        self.path.display()
                    )));
                }
            }
        }

        fn header(&self) -> Header {
            if let Some(owner) = &self.owner {
                return *owner.lock().unwrap_or_else(PoisonError::into_inner);
            }
            let pinned = self.pinned.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(header) = *pinned {
                return header;
            }
            drop(pinned);
            self.read_file().unwrap_or_else(|error| {
                eprintln!("harness_clock_unreadable error={error}");
                std::process::exit(2);
            })
        }

        pub(super) fn pin(&self) {
            if self.owner.is_none() {
                let header = self.header();
                *self.pinned.lock().unwrap_or_else(PoisonError::into_inner) = Some(header);
            }
        }

        pub(super) fn refresh(&self) {
            let mut pinned = self.pinned.lock().unwrap_or_else(PoisonError::into_inner);
            if pinned.is_some() {
                *pinned = Some(self.read_file().unwrap_or_else(|error| {
                    eprintln!("harness_clock_unreadable error={error}");
                    std::process::exit(2);
                }));
            }
        }

        fn instant_at(&self, raw: Duration) -> Instant {
            let (instant, anchor_raw) = self.anchor;
            if raw >= anchor_raw {
                instant + (raw - anchor_raw)
            } else {
                instant.checked_sub(anchor_raw - raw).unwrap_or(instant)
            }
        }

        pub(super) fn behaviour_monotonic(&self) -> Duration {
            let header = self.header();
            header.origin + header.advanced
        }

        pub(super) fn behaviour(&self) -> Instant {
            self.instant_at(self.behaviour_monotonic())
        }

        pub(super) fn wall(&self) -> SystemTime {
            let header = self.header();
            UNIX_EPOCH + header.wall_start + header.advanced
        }

        pub(super) fn wall_start(&self) -> SystemTime {
            UNIX_EPOCH + self.header().wall_start
        }

        pub(super) fn slept(&self) -> Duration {
            self.header().slept
        }

        pub(super) fn frozen_monotonic(&self) -> Duration {
            self.header().origin
        }

        pub(super) fn frozen_instant(&self) -> Instant {
            self.instant_at(self.frozen_monotonic())
        }

        pub(super) fn measures_real_time(&self) -> bool {
            self.header().flags & MEASURE_REAL_TIME != 0
        }

        pub(super) fn utc_offset(&self) -> i32 {
            self.header().utc_offset
        }

        fn opted_in(&self, watchdog: Watchdog) -> bool {
            let revision = self.header().opt_in_revision;
            if revision == 0 {
                return false;
            }
            let mut opted = self.opted_in.lock().unwrap_or_else(PoisonError::into_inner);
            if opted.0 != revision {
                let names = fs::read_to_string(opt_in_path(&self.path)).unwrap_or_default();
                *opted = (
                    revision,
                    names.lines().map(str::to_owned).collect::<Vec<_>>(),
                );
            }
            opted.1.iter().any(|name| name == watchdog.name())
        }

        pub(super) fn watchdog(&self, watchdog: Watchdog) -> Instant {
            if self.opted_in(watchdog) {
                self.record(watchdog, ON_MOCKED_TIME);
                return self.behaviour();
            }
            self.record(watchdog, SWITCHED_OFF);
            self.frozen_instant()
        }

        pub(super) fn watchdog_wall(&self, watchdog: Watchdog) -> SystemTime {
            if self.opted_in(watchdog) {
                self.record(watchdog, ON_MOCKED_TIME);
                return self.wall();
            }
            self.record(watchdog, SWITCHED_OFF);
            self.wall_start()
        }

        pub(super) fn watchdog_monotonic(&self, watchdog: Watchdog) -> Duration {
            if self.opted_in(watchdog) {
                self.record(watchdog, ON_MOCKED_TIME);
                return self.behaviour_monotonic();
            }
            self.record(watchdog, SWITCHED_OFF);
            self.frozen_monotonic()
        }

        /// Records a `watchdog` read (first read per clock revision, else at most once per second
        /// per process) for hang-guard reports and `still_waiting` checks.
        fn record(&self, watchdog: Watchdog, state: &str) {
            self.record_name(watchdog.name(), state);
        }

        pub(super) fn record_timer(&self, timer: super::Timer) {
            self.record_name(timer.name(), ON_BEHAVIOUR_TIME);
        }

        fn record_name(&self, name: &'static str, state: &str) {
            let now = real_instant();
            let revision = self.header().revision;
            {
                let mut recorded = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
                if recorded.get(name).is_some_and(|(last, seen)| {
                    *seen == revision && now.saturating_duration_since(*last) < RECORD_INTERVAL
                }) {
                    return;
                }
                recorded.insert(name, (now, revision));
            }
            let line = format!(
                "{} {} {} {revision} {state}\n",
                std::process::id(),
                name,
                real_unix_millis()
            );
            // Best effort: a record that cannot be written costs a hang report
            // a line, never a test its outcome.
            if let Some(records) = &self.records {
                let _ = records.send(line);
            }
        }
    }

    /// Offloads log writes to a dedicated thread so watchdog readers never perform disk I/O.
    fn start_recorder(log: PathBuf) -> Option<std::sync::mpsc::Sender<String>> {
        let (records, received) = std::sync::mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("harness-clock-records".to_owned())
            .spawn(move || {
                for line in received {
                    if let Ok(mut file) = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .mode(0o600)
                        .open(&log)
                    {
                        let _ = file.write_all(line.as_bytes());
                    }
                }
            })
            .ok()?;
        Some(records)
    }

    fn real_unix_millis() -> u128 {
        real_wall()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    }

    const SWITCHED_OFF: &str = "off";
    const ON_MOCKED_TIME: &str = "on";
    const ON_BEHAVIOUR_TIME: &str = "timer";

    fn revisions_read(clock: &Path, name: &str) -> Vec<u64> {
        let log = fs::read_to_string(waited_path(clock)).unwrap_or_default();
        log.lines()
            .filter_map(|line| {
                let fields = line.split(' ').collect::<Vec<_>>();
                (fields.len() == 5 && fields[1] == name)
                    .then(|| fields[3].parse().ok())
                    .flatten()
            })
            .collect()
    }

    fn opt_in_path(clock: &Path) -> PathBuf {
        clock.with_extension("watchdogs")
    }

    fn waited_path(clock: &Path) -> PathBuf {
        clock.with_extension("waited")
    }

    /// The test's hand on the session clock. There is one per process: a
    /// sealed test copy runs exactly one test, and every harness in it shares
    /// the one clock.
    pub struct HarnessClock {
        shared: &'static SharedClock,
        writer: File,
    }

    static OWNER: OnceLock<HarnessClock> = OnceLock::new();

    impl HarnessClock {
        /// Installs this process as the session clock owner in `directory` (idempotent on repeat
        /// calls). Process-wide side effect: call only in test processes sealed off from the host.
        pub fn install(directory: &Path) -> &'static Self {
            OWNER.get_or_init(|| {
                Self::create(directory).unwrap_or_else(|error| {
                    panic!(
                        "create the harness clock in {}: {error}",
                        directory.display()
                    )
                })
            })
        }

        fn create(directory: &Path) -> std::io::Result<Self> {
            let path = directory.join("harness.clock");
            let header = Header {
                origin: real_raw(libc::CLOCK_MONOTONIC).unwrap_or_default(),
                advanced: Duration::ZERO,
                flags: 0,
                opt_in_revision: 0,
                utc_offset: 0,
                revision: 0,
                wall_start: HARNESS_WALL_START,
                slept: Duration::ZERO,
            };
            let writer = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            writer.write_all_at(&header.encode(), 0)?;
            let shared = SharedClock::open(path, Some(header))?;
            if INSTALLED.set(shared).is_err() {
                return Err(std::io::Error::other(
                    "a harness clock is already installed in this process",
                ));
            }
            let shared = INSTALLED.get().expect("the clock just installed");
            link_toolkit();
            Ok(Self { shared, writer })
        }

        pub fn path(&self) -> &Path {
            &self.shared.path
        }

        fn update(&self, change: impl FnOnce(&mut Header)) {
            let owner = self
                .shared
                .owner
                .as_ref()
                .expect("the owner's clock keeps its header");
            let mut header = owner.lock().unwrap_or_else(PoisonError::into_inner);
            let revision = header.revision;
            change(&mut header);
            header.revision = header.revision.max(revision + 1);
            self.writer
                .write_all_at(&header.encode(), 0)
                .expect("publish the harness clock");
        }

        /// Moves behaviour and wall time forward by `by`, for every process
        /// of the session at once.
        pub fn advance(&self, by: Duration) {
            self.update(|header| header.advanced += by);
        }

        /// Has the machine sleep for `by`, for every process of the session
        /// at once: [`super::slept`] grows by it, while behaviour time, which
        /// stands still while a machine sleeps, does not move.
        pub fn sleep(&self, by: Duration) {
            self.update(|header| header.slept += by);
        }

        /// Nudges and checks twice so a wait that exited on its first look is not mistaken for
        /// still waiting.
        pub fn still_waiting(&self, watchdog: Watchdog, bound: &impl seeddesk_wait::Bound) -> bool {
            self.looked_again(watchdog.name(), bound) && self.looked_again(watchdog.name(), bound)
        }

        /// Whether something in the session is still waiting on `timer`, as
        /// [`HarnessClock::still_waiting`] answers it for a watchdog: a wait
        /// on a timer that ends looks at the clock once more and never again.
        pub fn still_waiting_on(
            &self,
            timer: super::Timer,
            bound: &impl seeddesk_wait::Bound,
        ) -> bool {
            self.looked_again(timer.name(), bound) && self.looked_again(timer.name(), bound)
        }

        /// Nudges the clock and waits until something in the session reads
        /// the watchdog or timer `name` at the nudged revision.
        fn looked_again(&self, name: &str, bound: &impl seeddesk_wait::Bound) -> bool {
            let directory = self
                .path()
                .parent()
                .expect("the clock lies in its session's directory");
            let changes = seeddesk_wait::Changes::of(directory)
                .unwrap_or_else(|error| panic!("watch the harness clock's records: {error}"));
            let mut nudged = 0;
            self.update(|header| {
                header.revision += 1;
                nudged = header.revision;
            });
            changes
                .wait_until(bound, || {
                    revisions_read(self.path(), name)
                        .iter()
                        .any(|revision| *revision >= nudged)
                })
                .unwrap_or_else(|error| panic!("watch the harness clock's records: {error}"))
        }

        pub fn elapsed(&self) -> Duration {
            self.shared.header().advanced
        }

        /// Puts `watchdog` on mocked time in every process of the session, for
        /// a test about that watchdog: its deadline passes when the test
        /// advances past it, and at no other time.
        pub fn opt_in_watchdog(&self, watchdog: Watchdog) {
            let path = opt_in_path(self.path());
            let mut names = fs::read_to_string(&path).unwrap_or_default();
            if names.lines().any(|name| name == watchdog.name()) {
                return;
            }
            names.push_str(watchdog.name());
            names.push('\n');
            let staged = path.with_extension("watchdogs-staged");
            seeddesk_atomic_file::write(&staged, names)
                .expect("stage the watchdogs on mocked time");
            fs::rename(&staged, &path).expect("publish the watchdogs on mocked time");
            self.update(|header| header.opt_in_revision += 1);
        }

        /// Makes every measurement in the session read real time, for a test
        /// about performance.
        pub fn measure_real_time(&self) {
            self.update(|header| header.flags |= MEASURE_REAL_TIME);
        }

        /// Sets a fixed timezone (`seconds` east of UTC) for all session processes from their next
        /// reading, without changing `wall()`—only civil local time changes.
        pub fn set_utc_offset(&self, seconds: i32) {
            assert!(
                seconds.unsigned_abs() < 86_400,
                "a time zone is less than a day away from UTC, not {seconds} seconds"
            );
            self.update(|header| header.utc_offset = seconds);
        }

        /// Overrides wall-time origin to `since_epoch` (`wall = since_epoch + advanced`) across all
        /// session processes without moving behaviour time; set before anything reads wall time.
        pub fn set_wall_start(&self, since_epoch: Duration) {
            self.update(|header| header.wall_start = since_epoch);
        }
    }

    /// Lists switched-off watchdogs read in the session (most recently read first) for hang-guard
    /// reports on unresponsive peers; empty if no harness or no reads.
    pub fn watchdog_report() -> String {
        let Some(clock) = INSTALLED.get() else {
            return String::new();
        };
        let Ok(log) = fs::read_to_string(waited_path(&clock.path)) else {
            return String::new();
        };
        let mut last: HashMap<(String, String), u128> = HashMap::new();
        for line in log.lines() {
            let mut fields = line.split(' ');
            let (Some(pid), Some(name), Some(at)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if fields.nth(1) != Some(SWITCHED_OFF) {
                continue;
            }
            let Ok(at) = at.parse::<u128>() else {
                continue;
            };
            let entry = last.entry((pid.to_owned(), name.to_owned())).or_default();
            *entry = (*entry).max(at);
        }
        let now = real_unix_millis();
        let mut entries = last.into_iter().collect::<Vec<_>>();
        entries.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
        let mut report = String::new();
        for ((pid, name), at) in entries {
            let ago = Duration::from_millis(u64::try_from(now.saturating_sub(at)).unwrap_or(0));
            let state = if ago <= STILL_WAITING {
                "still waiting"
            } else {
                "waited earlier"
            };
            report.push_str(&format!(
                "watchdog {name} in process {pid}: {state}, last read {}s ago (switched off under the harness)\n",
                ago.as_secs()
            ));
        }
        report
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_header_reads_back_whole_and_a_torn_one_is_refused() {
            let header = Header {
                origin: Duration::from_secs(41),
                advanced: Duration::from_millis(1_500),
                flags: MEASURE_REAL_TIME,
                opt_in_revision: 3,
                utc_offset: -5 * 3600,
                revision: 7,
                wall_start: Duration::from_secs(1_798_052_340),
                slept: Duration::from_secs(5),
            };
            let bytes = header.encode();
            assert_eq!(Header::decode(&bytes), Some(header));
            let mut torn_zone = bytes;
            torn_zone[64] ^= 1;
            assert_eq!(Header::decode(&torn_zone), None);
            let mut torn_revision = bytes;
            torn_revision[80] ^= 1;
            assert_eq!(Header::decode(&torn_revision), None);
            let mut torn_start = bytes;
            torn_start[96] ^= 1;
            assert_eq!(Header::decode(&torn_start), None);
            let mut torn_sleep = bytes;
            torn_sleep[112] ^= 1;
            assert_eq!(Header::decode(&torn_sleep), None);
            let mut torn = bytes;
            torn[16] ^= 1;
            assert_eq!(Header::decode(&torn), None);
            let mut other = bytes;
            other[0] ^= 1;
            assert_eq!(Header::decode(&other), None);
        }

        #[test]
        fn a_read_that_meets_a_half_written_header_waits_for_the_write() {
            use std::os::fd::AsFd;
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("harness.clock");
            let header = Header {
                origin: Duration::from_secs(41),
                advanced: Duration::from_millis(1_500),
                flags: 0,
                opt_in_revision: 0,
                utc_offset: 0,
                revision: 7,
                wall_start: HARNESS_WALL_START,
                slept: Duration::ZERO,
            };
            // The owner's write half done: the advance is there, its
            // complement not yet.
            let mut half = header.encode();
            half[24..32].copy_from_slice(&[0; 8]);
            assert_eq!(Header::decode(&half), None);
            let owner = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            owner.write_all_at(&half, 0).unwrap();

            // The owner finishes only once the read is waiting for it, as an
            // owner descheduled in the middle of its write does. Reading
            // again at once instead runs out of looks before that.
            let awaited = TORN_HEADER_AWAITED.subscribe().unwrap();
            let reader = {
                let path = path.clone();
                seeddesk_wait::spawn(std::thread::Builder::new(), move || {
                    SharedClock::open(path, None).and_then(|clock| clock.read_file())
                })
                .unwrap()
            };
            let first = seeddesk_wait::first_ready(
                &[
                    (awaited.as_fd(), seeddesk_wait::Interest::Readable),
                    (reader.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &seeddesk_wait::Once::after(Duration::from_secs(60)),
            )
            .unwrap();
            if first != Some(0) {
                let outcome = reader.is_finished().then(|| reader.join().unwrap());
                panic!("the read never waited for the half-written header: {outcome:?}");
            }
            owner.write_all_at(&header.encode(), 0).unwrap();
            assert_eq!(reader.join().unwrap().unwrap(), header);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two readings bound the sleep between them from both sides, so time
    /// that passed between the reads of one reading never counts as sleep.
    #[test]
    fn only_a_sleep_beyond_both_bounds_counts() {
        let reading = |at_least, at_most| Slept {
            at_least: Duration::from_millis(at_least),
            at_most: Duration::from_millis(at_most),
        };
        let earlier = reading(1_000, 1_003);
        for (later, slept) in [
            (reading(1_000, 1_003), None),
            (reading(1_001, 1_001), None),
            (reading(1_003, 1_009), None),
            (reading(1_004, 1_004), Some(1)),
            (reading(61_003, 61_004), Some(60_000)),
        ] {
            assert_eq!(
                later.since(earlier),
                slept.map(Duration::from_millis),
                "{later:?}"
            );
        }
    }

    /// A kernel wait's timeout or interruption is taken by the helper and
    /// never answered: only the event's own answer, or the caller's stop,
    /// ends the waiting.
    #[test]
    fn a_kernel_deadline_passing_is_never_an_answer() {
        let mut errors = vec![
            std::io::Error::from_raw_os_error(libc::EBADF),
            std::io::Error::from_raw_os_error(libc::EINTR),
            std::io::Error::from_raw_os_error(libc::ETIMEDOUT),
            std::io::Error::from_raw_os_error(libc::ETIME),
        ];
        let mut waits = 0;
        let answered = kernel_deadlines(
            || Some(Duration::ZERO),
            Duration::from_millis(100),
            || true,
            |_| -> std::io::Result<()> {
                waits += 1;
                Err(errors.pop().unwrap())
            },
        );
        assert_eq!(waits, 4);
        assert_eq!(
            answered.unwrap().unwrap_err().raw_os_error(),
            Some(libc::EBADF)
        );

        // Only the system call's errnos mean "look again": an error carrying
        // no errno is the event's own answer, whatever its kind.
        for kind in [
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::Interrupted,
        ] {
            let mut waits = 0;
            let answered = kernel_deadlines(
                || Some(Duration::ZERO),
                Duration::from_millis(100),
                || true,
                |_| -> std::io::Result<()> {
                    waits += 1;
                    Err(kind.into())
                },
            );
            assert_eq!(waits, 1, "{kind:?}");
            assert_eq!(answered.unwrap().unwrap_err().kind(), kind);
        }

        let mut stops = 0;
        let stopped = kernel_deadlines(
            || Some(Duration::ZERO),
            Duration::from_millis(100),
            || {
                stops += 1;
                stops < 3
            },
            |_| -> std::io::Result<()> { Err(std::io::Error::from_raw_os_error(libc::ETIME)) },
        );
        assert!(stopped.is_none(), "only the caller's condition ends it");
    }

    /// Each deadline lies at least the minimum step ahead, so the loop never
    /// spins, a step of zero included, in every build, and a clock the kernel
    /// cannot read is an error, never a deadline at zero.
    #[test]
    fn kernel_deadlines_never_spin_and_an_unreadable_clock_is_an_error() {
        for step in [Duration::ZERO, Duration::from_micros(1)] {
            let deadlines = std::cell::RefCell::new(Vec::new());
            let _ = kernel_deadlines(
                || Some(Duration::from_secs(5)),
                step,
                || deadlines.borrow().len() < 2,
                |deadline| -> std::io::Result<()> {
                    deadlines.borrow_mut().push(deadline.syscall_nanos());
                    Err(std::io::Error::from_raw_os_error(libc::ETIMEDOUT))
                },
            );
            let expected = (Duration::from_secs(5) + MIN_KERNEL_STEP).as_nanos() as i64;
            assert_eq!(deadlines.into_inner(), vec![expected, expected], "{step:?}");
        }

        let mut waited = false;
        let unreadable = kernel_deadlines(
            || None,
            Duration::from_millis(100),
            || true,
            |_| -> std::io::Result<()> {
                waited = true;
                Ok(())
            },
        );
        assert!(unreadable.unwrap().is_err());
        assert!(!waited);

        // The clock is read before every wait, so it failing after a wait
        // timed out is an error at the next wait, which never starts.
        let mut readings = vec![None, Some(Duration::from_secs(5))];
        let mut waits = 0;
        let unreadable_later = kernel_deadlines(
            || readings.pop().unwrap(),
            Duration::from_millis(100),
            || true,
            |_| -> std::io::Result<()> {
                waits += 1;
                Err(std::io::Error::from_raw_os_error(libc::ETIME))
            },
        );
        assert_eq!(
            unreadable_later.unwrap().unwrap_err().to_string(),
            "the kernel's monotonic clock cannot be read"
        );
        assert_eq!(waits, 1);
        assert_eq!(
            format!("{:?}", KernelDeadline(Duration::ZERO)),
            "KernelDeadline(..)"
        );
    }

    #[test]
    fn the_harness_zone_is_utc_and_its_day_starts_at_noon() {
        let seconds = libc::time_t::try_from(HARNESS_WALL_START.as_secs()).unwrap();
        let tm = zoned_time(seconds, 0).unwrap();
        assert_eq!(
            (
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec,
                tm.tm_gmtoff
            ),
            (2026, 1, 1, 12, 0, 0, 0)
        );
    }

    #[test]
    fn a_harness_zone_names_the_same_instant_by_its_own_civil_time_and_back() {
        let noon = libc::time_t::try_from(HARNESS_WALL_START.as_secs()).unwrap();
        for (offset, hour, day, name) in [
            (3600, 13, 1, "UTC+01:00"),
            (-5 * 3600 - 1800, 6, 1, "UTC-05:30"),
            (13 * 3600, 1, 2, "UTC+13:00"),
        ] {
            let tm = zoned_time(noon, offset).unwrap();
            assert_eq!(
                (tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_gmtoff),
                (
                    day,
                    hour,
                    if offset % 3600 == 0 { 0 } else { 30 },
                    offset.into()
                ),
                "{name}"
            );
            // SAFETY: zoned_time names its zone with a string it keeps.
            let named = unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) };
            assert_eq!(named.to_str(), Ok(name));
            let mut back = tm;
            // SAFETY: a valid broken-down time timegm reads.
            let civil = unsafe { libc::timegm(&raw mut back) };
            assert_eq!(
                civil - libc::time_t::from(offset),
                noon,
                "{name} names noon UTC"
            );
        }
    }
}

//! Deterministic virtual-clock protocol for the `footage` feature (never production): apps start at
//! `SEEDDESK_FOOTAGE_TIME`, advance via the recorder's Wayland global, and signal completion before
//! each frame is composited. [`Hold`] keeps async worker results within the triggering event turn
//! regardless of thread speed (no-op without the feature).

#[cfg(feature = "footage")]
pub(crate) use recorder::*;

/// Call `finish` on the worker when the result is published, then drop on the UI loop once
/// consumed.
#[must_use = "a hold ends when it is dropped"]
#[derive(Debug)]
pub struct Hold {
    finished: bool,
}

impl Hold {
    pub fn new() -> Self {
        #[cfg(feature = "footage")]
        recorder::hold();
        Self { finished: false }
    }

    /// The work is done and its result published: the loop may go on and
    /// take it in. The answer stays held until this hold is dropped.
    pub fn finish(&mut self) {
        if !self.finished {
            self.finished = true;
            #[cfg(feature = "footage")]
            recorder::finish();
        }
    }
}

/// Never pass `true` while waiting for user input, or the footage recorder will hang waiting for
/// the app.
pub fn hold_while(busy: bool) {
    thread_local! {
        static HELD: std::cell::RefCell<Option<Hold>> = const { std::cell::RefCell::new(None) };
    }
    HELD.with(|held| {
        let mut held = held.borrow_mut();
        match (busy, held.is_some()) {
            (true, false) => {
                let mut hold = Hold::new();
                // Call `finish` immediately so the loop does not block on a worker while still
                // holding the answer.
                hold.finish();
                *held = Some(hold);
            }
            (false, true) => *held = None,
            _ => {}
        }
    });
}

/// Returns the recorder's wall clock when running under footage (always `None` without the
/// feature). Use this off the event loop (e.g. in workers stamping readings); on-loop callers use
/// [`crate::shell::Desk::wall`].
#[must_use]
pub fn wall() -> Option<std::time::SystemTime> {
    #[cfg(feature = "footage")]
    {
        recorder::wall()
    }
    #[cfg(not(feature = "footage"))]
    {
        None
    }
}

impl Default for Hold {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.finish();
        #[cfg(feature = "footage")]
        recorder::release();
    }
}

#[cfg(feature = "footage")]
mod recorder {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// The variable naming the recorder's time when it started this app:
    /// `<nanoseconds since the session began> <nanoseconds since the epoch>`.
    pub(crate) const TIME_VARIABLE: &str = "SEEDDESK_FOOTAGE_TIME";

    /// This process's own instant at the recorder's starting time, and that
    /// time: every later time is the same distance from both.
    static ANCHOR: OnceLock<(Instant, u64)> = OnceLock::new();
    static ELAPSED: AtomicU64 = AtomicU64::new(0);
    static WALL: AtomicU64 = AtomicU64::new(0);
    static HOLDS: AtomicUsize = AtomicUsize::new(0);
    static WORKING: Mutex<usize> = Mutex::new(0);
    static WORKED: Condvar = Condvar::new();
    static WAKE: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

    /// Takes the recorder's starting time, when it gave one, and puts the
    /// shared toolkit's clock on it. True when this app runs for footage.
    pub(crate) fn start_from_environment() -> bool {
        let Some(value) = std::env::var_os(TIME_VARIABLE) else {
            return false;
        };
        let value = value.to_string_lossy();
        let mut parts = value.split(' ').map(str::parse::<u64>);
        let (Some(Ok(elapsed)), Some(Ok(wall)), None) = (parts.next(), parts.next(), parts.next())
        else {
            eprintln!("{TIME_VARIABLE} is not two whole numbers of nanoseconds");
            std::process::exit(2);
        };
        if ANCHOR.set((Instant::now(), elapsed)).is_err() {
            return true;
        }
        ELAPSED.store(elapsed, Ordering::Release);
        WALL.store(wall, Ordering::Release);
        seeddesk_ui::clock::install(seeddesk_ui::clock::Source {
            behaviour: now,
            measurement: machine,
            measurement_wall: machine_wall,
        });
        true
    }

    pub(crate) fn running() -> bool {
        ANCHOR.get().is_some()
    }

    pub(crate) fn set(elapsed: u64, wall: u64) {
        ELAPSED.fetch_max(elapsed, Ordering::AcqRel);
        WALL.fetch_max(wall, Ordering::AcqRel);
    }

    pub(crate) fn now() -> Instant {
        let (anchor, start) = *ANCHOR.get().expect("footage time started");
        anchor + Duration::from_nanos(ELAPSED.load(Ordering::Acquire).saturating_sub(start))
    }

    pub(crate) fn wall() -> Option<SystemTime> {
        running().then(|| UNIX_EPOCH + Duration::from_nanos(WALL.load(Ordering::Acquire)))
    }

    #[allow(clippy::disallowed_methods)] // Measurements stay on the machine.
    fn machine() -> Instant {
        Instant::now()
    }

    #[allow(clippy::disallowed_methods)] // Measurements stay on the machine.
    fn machine_wall() -> SystemTime {
        SystemTime::now()
    }

    /// Whether a held answer is outstanding: work still running, or its
    /// result not yet taken in by the loop.
    pub(crate) fn held() -> bool {
        HOLDS.load(Ordering::Acquire) > 0
    }

    pub(crate) fn wake_with(wake: impl Fn() + Send + 'static) {
        *WAKE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(wake));
    }

    pub(super) fn hold() {
        HOLDS.fetch_add(1, Ordering::AcqRel);
        *WORKING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
    }

    pub(super) fn finish() {
        let mut working = WORKING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *working -= 1;
        if *working == 0 {
            WORKED.notify_all();
        }
    }

    pub(super) fn release() {
        if HOLDS.fetch_sub(1, Ordering::AcqRel) == 1 {
            if let Some(wake) = &*WAKE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
            {
                wake();
            }
        }
    }

    /// Blocks until all held work finishes so the turn observes every triggered result. The
    /// recorder clock freezes meanwhile, so a non-terminating worker intentionally surfaces as a
    /// recorder hang.
    pub(crate) fn await_work() {
        let mut working = WORKING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *working > 0 {
            working = WORKED
                .wait(working)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

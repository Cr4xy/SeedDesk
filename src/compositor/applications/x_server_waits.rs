//! Ending an X server that holds up or floods the desktop.
//!
//! The broker is the window manager of every X server it starts, and that
//! window manager runs on the broker's one event loop: the loop that draws,
//! takes input and answers every Wayland client. It waits for its server's
//! answers on that loop with no deadline of its own, and some of what the
//! desktop does asks every server at once: a display change reads each
//! server's primary output back. A server that stops answering — wedged in
//! its graphics driver, stopped, starved — would hold up the whole desktop
//! until the session's own watchdog ended the session. (A client's server
//! grab cannot do it: a rootless Xwayland honours `GrabServer` from its
//! window manager alone.)
//!
//! The window manager's connection tells an [`XServerWait`] whenever a call
//! that can wait for its server begins and ends. One thread watches every
//! server's record: while no call is waiting it sleeps with no deadline at
//! all, and while one is, it sleeps until that call would have waited
//! [`X_SERVER_ANSWER_LIMIT`]. A call still waiting then ends its server: the
//! broker's end of the window manager's connection is shut down, so the call
//! returns an error at once, and the server's process is killed. A server that
//! sends its window manager more unhandled events than it can hold is ended by
//! the same path from the window manager's event thread. The window manager
//! reports its connection closed, and the broker retires the server and its
//! windows exactly as it does for a server that died on its own. Only that
//! application's X windows close, and the person is told why.

use super::*;
use smithay::utils::x11rb::MAX_HELD_X_EVENTS;
use smithay::xwayland::xwm::XwmServerWaits;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, Weak};

/// Max wait for one X server before ending it (normal replies take microseconds to milliseconds).
/// Well inside the 30s `WATCHDOG_TIMEOUT` so one hung app costs only its X windows, not the
/// session.
pub(super) const X_SERVER_ANSWER_LIMIT: Duration = Duration::from_secs(5);

/// Capped below the 15s supervisor watchdog keepalive pulse so multiple hung servers cannot starve
/// the main loop.
pub(super) const X_SERVER_PASS_LIMIT: Duration = Duration::from_secs(11);

/// Prevents starting an X11 wait with a tiny remaining budget whose tight deadline could kill a
/// responsive server.
pub(super) const X_SERVER_MIN_PASS_REMAINDER: Duration = Duration::from_millis(250);

/// A wait this long is named in the journal: the desktop stood still for it, although the server
/// answered in the end.
pub(super) const X_SERVER_SLOW_ANSWER: Duration = Duration::from_millis(250);

pub(super) const X_SERVER_ANSWER: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.x_server_answer");

/// The watcher of every X server's waits: its thread, which ends when this
/// is dropped.
pub(super) struct XServerWaits {
    watched: Arc<Watched>,
    thread: Option<std::thread::JoinHandle<()>>,
}

struct Watched {
    servers: Mutex<Vec<Weak<XServerWait>>>,
    schedule: Mutex<Schedule>,
    /// Readable when the watcher has to look again: a call began waiting
    /// while it slept with no deadline, a tighter deadline was installed
    /// while it slept until a later one, or it is asked to stop.
    wake: seeddesk_wait::Wake,
    stop: AtomicBool,
    answer_limit: Duration,
    pass_limit: Duration,
    #[cfg(test)]
    observed: seeddesk_wait::Shared<Observation>,
}

/// Coordinated under one lock so concurrent deadline updates never miss a watcher wakeup.
#[derive(Default)]
struct Schedule {
    /// Whether the watcher is sleeping with no deadline.
    idle: bool,
    sleeping_until: Option<Instant>,
    /// Earliest deadline installed by a concurrent `begin()` or `begin_pass()`
    /// since the current review began scanning.
    earliest_unreviewed: Option<Instant>,
    pass: Option<ActivePass>,
}

#[derive(Clone, Copy)]
struct ActivePass {
    budget: Duration,
    spent: Duration,
    depth: usize,
}

impl ActivePass {
    fn remaining(self) -> Duration {
        self.budget.saturating_sub(self.spent)
    }
}

/// Cumulative wait budget across a sequential multi-X-server pass; every wait is bounded by both
/// `X_SERVER_ANSWER_LIMIT` and remaining pass budget. Nested passes inherit the outer budget
/// without extending it.
pub(super) struct XServerPass {
    watched: Arc<Watched>,
    min_remainder: Duration,
}

impl XServerPass {
    pub(super) fn remaining(&self) -> Duration {
        let schedule = self.watched.schedule();
        schedule.pass.map_or(Duration::ZERO, ActivePass::remaining)
    }

    #[cfg(test)]
    pub(super) fn spent(&self) -> Duration {
        let schedule = self.watched.schedule();
        schedule.pass.map_or(Duration::ZERO, |pass| pass.spent)
    }

    /// Whether this pass has too little budget left to start a blocking wait on
    /// another X server safely.
    pub(super) fn exhausted(&self) -> bool {
        let remaining = self.remaining();
        remaining.is_zero() || remaining < self.min_remainder
    }
}

impl Drop for XServerPass {
    fn drop(&mut self) {
        let finished_spent = {
            let mut schedule = self.watched.schedule();
            if let Some(pass) = &mut schedule.pass {
                pass.depth = pass.depth.saturating_sub(1);
                if pass.depth == 0 {
                    let spent = pass.spent;
                    schedule.pass = None;
                    Some(spent)
                } else {
                    None
                }
            } else {
                None
            }
        };
        #[cfg(test)]
        if let Some(spent) = finished_spent {
            self.watched.observed.update(|observed| {
                observed.passes_finished += 1;
                observed.last_pass_spent = spent;
            });
        }
        #[cfg(not(test))]
        let _ = finished_spent;
    }
}

/// Why the broker ended an X server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    /// The server stopped answering its window manager within the wait limit.
    HeldUp,
    /// The server sent more unhandled events than its window manager can hold.
    Flooded,
}

enum EndCause {
    HeldUp(Duration),
    Flooded(usize),
}

/// One X server's waits, as its window manager's connection reports them.
pub(super) struct XServerWait {
    display_number: u32,
    application_id: String,
    /// Dup of the WM socket; shutdown() ends the connection for any waiting thread.
    connection: UnixStream,
    /// The server's process, ended with its connection: a server that
    /// stopped answering may never notice its Wayland connection closing.
    process: OwnedFd,
    calls: Mutex<Calls>,
    ended: OnceLock<Ended>,
    held_event_limit: AtomicUsize,
    watched: Arc<Watched>,
}

#[derive(Default)]
struct Calls {
    waiting: u32,
    /// When the present wait began, on [`X_SERVER_ANSWER`]'s clock: the
    /// moment a call began while none was waiting.
    since: Option<Instant>,
}

impl XServerWaits {
    pub(super) fn start() -> io::Result<Self> {
        Self::start_with_limits(X_SERVER_ANSWER_LIMIT, X_SERVER_PASS_LIMIT)
    }

    pub(super) fn start_with_limits(
        answer_limit: Duration,
        pass_limit: Duration,
    ) -> io::Result<Self> {
        let watched = Arc::new(Watched {
            servers: Mutex::new(Vec::new()),
            schedule: Mutex::new(Schedule::default()),
            wake: seeddesk_wait::Wake::new()?,
            stop: AtomicBool::new(false),
            answer_limit,
            pass_limit,
            #[cfg(test)]
            observed: seeddesk_wait::Shared::default(),
        });
        let thread = std::thread::Builder::new()
            .name("x-server-waits".to_owned())
            .spawn({
                let watched = Arc::clone(&watched);
                move || watched.run()
            })?;
        Ok(Self {
            watched,
            thread: Some(thread),
        })
    }

    pub(super) fn begin_pass(&self) -> XServerPass {
        self.watched.begin_pass(self.watched.pass_limit)
    }

    #[cfg(test)]
    pub(super) fn begin_pass_with_budget(&self, budget: Duration) -> XServerPass {
        self.watched.begin_pass(budget)
    }

    pub(super) fn watch(
        &self,
        display_number: u32,
        application_id: &str,
        connection: &UnixStream,
        process: OwnedFd,
    ) -> io::Result<Arc<XServerWait>> {
        let server = Arc::new(XServerWait {
            display_number,
            application_id: application_id.to_owned(),
            connection: connection.try_clone()?,
            process,
            calls: Mutex::default(),
            ended: OnceLock::new(),
            held_event_limit: AtomicUsize::new(MAX_HELD_X_EVENTS),
            watched: Arc::clone(&self.watched),
        });
        let mut servers = self.watched.servers();
        servers.retain(|server| server.strong_count() > 0);
        servers.push(Arc::downgrade(&server));
        Ok(server)
    }
}

impl Drop for XServerWaits {
    fn drop(&mut self) {
        self.watched.stop.store(true, Ordering::SeqCst);
        // A wake that cannot be written is a full counter, readable already.
        let _ = self.watched.wake.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Watched {
    fn servers(&self) -> std::sync::MutexGuard<'_, Vec<Weak<XServerWait>>> {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn schedule(&self) -> std::sync::MutexGuard<'_, Schedule> {
        self.schedule.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin_pass(self: &Arc<Self>, budget: Duration) -> XServerPass {
        let now = X_SERVER_ANSWER.now();
        let (effective_budget, should_wake) = {
            let mut schedule = self.schedule();
            let effective_budget = match &mut schedule.pass {
                Some(active) => {
                    active.depth += 1;
                    active.budget
                }
                None => {
                    schedule.pass = Some(ActivePass {
                        budget,
                        spent: Duration::ZERO,
                        depth: 1,
                    });
                    budget
                }
            };
            let remaining = schedule.pass.map_or(Duration::ZERO, ActivePass::remaining);
            let deadline = now + self.answer_limit.min(remaining);
            let should_wake = schedule
                .sleeping_until
                .is_some_and(|sleeping| deadline < sleeping);
            if should_wake {
                schedule.earliest_unreviewed = Some(
                    schedule
                        .earliest_unreviewed
                        .map_or(deadline, |existing| existing.min(deadline)),
                );
            }
            (effective_budget, should_wake)
        };
        if should_wake {
            // A wake that cannot be written is a full counter, readable already.
            let _ = self.wake.wake();
        }
        XServerPass {
            watched: Arc::clone(self),
            min_remainder: X_SERVER_MIN_PASS_REMAINDER.min(effective_budget / 4),
        }
    }

    fn run(&self) {
        while !self.stop.load(Ordering::SeqCst) {
            let next = loop {
                let pass_remaining = {
                    let mut schedule = self.schedule();
                    schedule.idle = false;
                    schedule.sleeping_until = None;
                    schedule.earliest_unreviewed = None;
                    schedule.pass.map(ActivePass::remaining)
                };
                let next = self.review(pass_remaining);
                let retry = {
                    let mut schedule = self.schedule();
                    if schedule
                        .earliest_unreviewed
                        .is_some_and(|earliest| next.is_none_or(|next| earliest < next))
                    {
                        true
                    } else {
                        schedule.sleeping_until = next;
                        schedule.idle = next.is_none();
                        false
                    }
                };
                if !retry {
                    #[cfg(test)]
                    self.observed.update(|observed| {
                        observed.reviews += 1;
                        observed.deadline = next;
                        observed.parked = next.is_none();
                    });
                    break next;
                }
            };
            let waited = match next {
                Some(deadline) => seeddesk_wait::ready(
                    &self.wake,
                    seeddesk_wait::Interest::Readable,
                    &X_SERVER_ANSWER.until(deadline),
                ),
                None => seeddesk_wait::ready(
                    &self.wake,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Forever,
                ),
            };
            if let Err(error) = waited.and_then(|_| self.wake.clear()) {
                error!(
                    event = "x_server_waits_stopped",
                    error = %error,
                    "an X server that stops answering will hold up the desktop"
                );
                return;
            }
            #[cfg(test)]
            self.observed.update(|observed| observed.parked = false);
        }
    }

    /// Ends every server a call has waited on for the limit (or remaining pass
    /// budget), and answers when the next call still waiting reaches it.
    fn review(&self, pass_remaining: Option<Duration>) -> Option<Instant> {
        let now = X_SERVER_ANSWER.now();
        let mut next: Option<Instant> = None;
        let mut servers = self.servers();
        servers.retain(|server| server.strong_count() > 0);
        for server in servers.iter().filter_map(Weak::upgrade) {
            let Some(since) = server.waiting_since() else {
                continue;
            };
            if server.ended() {
                continue;
            }
            let limit = pass_remaining.map_or(self.answer_limit, |remaining| {
                self.answer_limit.min(remaining)
            });
            let deadline = since + limit;
            if now >= deadline {
                server.end_server(EndCause::HeldUp(now.saturating_duration_since(since)));
            } else {
                next = Some(next.map_or(deadline, |next| next.min(deadline)));
            }
        }
        next
    }
}

impl XServerWait {
    fn lock(&self) -> std::sync::MutexGuard<'_, Calls> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waiting_since(&self) -> Option<Instant> {
        self.lock().since
    }

    /// Whether the broker ended this server for holding up or flooding the
    /// desktop.
    pub(super) fn ended(&self) -> bool {
        self.ended.get().is_some()
    }

    /// Why the broker ended this server, if it did.
    pub(super) fn ended_for(&self) -> Option<Ended> {
        self.ended.get().copied()
    }

    fn end_server(&self, cause: EndCause) {
        let reason = match cause {
            EndCause::HeldUp(_) => Ended::HeldUp,
            EndCause::Flooded(_) => Ended::Flooded,
        };
        // Said before the connection is shut down: the window manager's
        // report of its closed connection, which the shutdown causes, has to
        // find it said to tell the person why the windows closed.
        if self.ended.set(reason).is_err() {
            return;
        }
        match cause {
            EndCause::HeldUp(waited) => {
                error!(
                    event = "x_server_held_up_desktop",
                    application_id = %self.application_id,
                    display_number = self.display_number,
                    waited_ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
                    "an X server stopped answering its window manager, so it is ended; only its application's X windows close"
                );
            }
            EndCause::Flooded(limit) => {
                error!(
                    event = "x_server_flooded_window_manager",
                    application_id = %self.application_id,
                    display_number = self.display_number,
                    held_event_limit = limit,
                    "an X server sent its window manager more events than it can hold, so it is ended; only its application's X windows close"
                );
            }
        }
        // The connection first, which returns the waiting call an error at
        // once whatever the server's process tree holds, then the process,
        // which a server that stopped answering would never end itself.
        let ended = self
            .connection
            .shutdown(Shutdown::Both)
            .and_then(|()| signal(&self.process, libc::SIGKILL));
        if let Err(error) = ended {
            error!(
                event = "x_server_end_failed",
                display_number = self.display_number,
                error = %error,
                "the X server holding up the desktop could not be ended"
            );
        }
    }
}

/// Sends `signal` to the process `pidfd` pins. A process that already ended
/// has nothing left to end.
fn signal(pidfd: &OwnedFd, signal: i32) -> io::Result<()> {
    // SAFETY: the descriptor pins the process; the signal carries no
    // userspace payload.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    match result {
        0 => Ok(()),
        _ => match io::Error::last_os_error() {
            error if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            error => Err(error),
        },
    }
}

impl std::fmt::Debug for XServerWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("XServerWait")
            .field("display_number", &self.display_number)
            .field("ended", &self.ended())
            .finish_non_exhaustive()
    }
}

impl XwmServerWaits for XServerWait {
    fn begin(&self) {
        let now = X_SERVER_ANSWER.now();
        let first = {
            let mut calls = self.lock();
            calls.waiting += 1;
            if calls.waiting == 1 {
                calls.since = Some(now);
            }
            calls.waiting == 1
        };
        if first {
            let should_wake = {
                let mut schedule = self.watched.schedule();
                let limit = schedule.pass.map_or(self.watched.answer_limit, |pass| {
                    self.watched.answer_limit.min(pass.remaining())
                });
                let deadline = now + limit;
                schedule.earliest_unreviewed = Some(
                    schedule
                        .earliest_unreviewed
                        .map_or(deadline, |existing| existing.min(deadline)),
                );
                if schedule.idle {
                    schedule.idle = false;
                    true
                } else {
                    schedule
                        .sleeping_until
                        .is_some_and(|sleeping| deadline < sleeping)
                }
            };
            if should_wake {
                // A wake that cannot be written is a full counter, readable already.
                let _ = self.watched.wake.wake();
            }
        }
        #[cfg(test)]
        self.watched.observed.update(|observed| observed.calls += 1);
    }

    fn end(&self) {
        let elapsed = {
            let mut calls = self.lock();
            calls.waiting = calls.waiting.saturating_sub(1);
            if calls.waiting == 0 {
                calls
                    .since
                    .take()
                    .map(|since| X_SERVER_ANSWER.now().saturating_duration_since(since))
            } else {
                None
            }
        };
        if let Some(elapsed) = elapsed {
            let mut schedule = self.watched.schedule();
            if let Some(pass) = &mut schedule.pass {
                pass.spent = pass.spent.saturating_add(elapsed);
            }
            drop(schedule);
            if elapsed >= X_SERVER_SLOW_ANSWER {
                warn!(
                    event = "x_server_slow_answer",
                    application_id = %self.application_id,
                    display_number = self.display_number,
                    waited_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    "the desktop waited for an X server"
                );
            }
        }
        #[cfg(test)]
        self.watched.observed.update(|observed| observed.calls += 1);
    }

    fn held_event_limit(&self) -> usize {
        self.held_event_limit.load(Ordering::SeqCst)
    }

    fn overflowed(&self, limit: usize) {
        self.end_server(EndCause::Flooded(limit));
        #[cfg(test)]
        self.watched
            .observed
            .update(|observed| observed.overflows += 1);
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::compositor) struct Observation {
    pub(in crate::compositor) reviews: u64,
    /// When the next call still waiting reaches the limit, as the watcher
    /// last looked.
    pub(in crate::compositor) deadline: Option<Instant>,
    /// Whether the watcher sleeps with no deadline.
    pub(in crate::compositor) parked: bool,
    /// How many calls began or ended.
    pub(in crate::compositor) calls: u64,
    /// How many outer multi-server passes have finished.
    pub(in crate::compositor) passes_finished: u64,
    pub(in crate::compositor) last_pass_spent: Duration,
    /// How many servers exceeded their window manager's held-event limit.
    pub(in crate::compositor) overflows: u64,
}

#[cfg(test)]
#[derive(Clone)]
pub(in crate::compositor) struct XServerWaitsObserver(Arc<Watched>);

#[cfg(test)]
impl XServerWaits {
    pub(in crate::compositor) fn observer(&self) -> XServerWaitsObserver {
        XServerWaitsObserver(Arc::clone(&self.watched))
    }
}

#[cfg(test)]
impl XServerWaitsObserver {
    /// Waits until `condition` holds of what the watcher shows, re-asked
    /// whenever the watcher looks or a call begins or ends.
    pub(in crate::compositor) fn until(
        &self,
        what: &str,
        mut condition: impl FnMut(&Observation) -> bool,
    ) -> Observation {
        let guard = seeddesk_test_seal::hang_guard::deadline(super::headless::HANG_GUARD);
        *self
            .0
            .observed
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(guard),
                |observed| condition(observed),
            )
            .unwrap_or_else(|| panic!("the X server watcher never showed {what}"))
    }
}

#[cfg(test)]
impl XServerWait {
    /// Lowers the held-event limit for this server before its window manager
    /// starts, for deterministic overflow and repeat-coalescing tests.
    pub(in crate::compositor) fn limit_held_events(&self, limit: usize) {
        self.held_event_limit.store(limit, Ordering::SeqCst);
    }

    /// When the present wait on this server began, while one is waiting:
    /// what tells one wait from the next.
    pub(in crate::compositor) fn wait_began(&self) -> Option<Instant> {
        self.waiting_since()
    }

    /// Sends the server's process `signal`, as something outside the
    /// desktop would: stopping it makes a server that answers nobody.
    pub(in crate::compositor) fn signal_process(&self, signal: i32) -> io::Result<()> {
        self::signal(&self.process, signal)
    }

    pub(in crate::compositor) fn wait_for_process_end(&self) {
        let guard = seeddesk_test_seal::hang_guard::deadline(super::headless::HANG_GUARD);
        let ended = seeddesk_wait::ready(&self.process, seeddesk_wait::Interest::Readable, &|| {
            seeddesk_test_seal::hang_guard::remaining(guard)
        })
        .expect("wait for the X server's process");
        assert!(ended, "the X server's process never ended");
    }
}

#[cfg(test)]
#[path = "x_server_waits_tests.rs"]
mod tests;

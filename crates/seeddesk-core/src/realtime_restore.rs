//! Giving demoted threads their realtime priority back, under control.
//!
//! The `SIGXCPU` handler demotes every recorded thread. The kernel keeps a
//! demoted thread's count of realtime processor time: `rt.timeout` is zeroed
//! only when a thread wakes as a realtime one, never by sleeping as an
//! ordinary one. A thread promoted while it runs could therefore meet
//! `SIGXCPU` again on its next tick, so a thread is promoted while it is
//! blocked, and counts as restored only once it is seen to have blocked as a
//! realtime thread. One that keeps running is demoted again.
//!
//! [`RealtimeRestoration`] decides when to try and when to stop: each try is
//! one step further from the demotion, and their number is fixed for the
//! process's life. There is no niceness fallback.

use std::{
    cell::RefCell,
    fs,
    sync::{atomic::AtomicI32, Mutex, PoisonError},
};

use super::*;

/// Tries a process has to restore its demoted threads, for its whole life.
pub const RESTORATION_ATTEMPTS: u32 = 5;
/// How long after a demotion the first try waits; each later one waits
/// [`RESTORATION_BACKOFF`] times as long as the one before it.
pub const RESTORATION_DELAY: Duration = Duration::from_secs(5);
pub const RESTORATION_BACKOFF: u32 = 3;

/// Cadence of looks at a thread that has not blocked yet.
const LOOK_INTERVAL: Duration = Duration::from_millis(2);
/// Looks at one thread before its try is over.
const MAX_LOOKS: u32 = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestorationPlan {
    After(Duration),
    /// Every try is used up: the threads stay demoted until the process ends.
    Exhausted,
}

#[derive(Debug, Default)]
pub struct RealtimeRestoration {
    attempts: u32,
    due: Option<Instant>,
    running: bool,
}

impl RealtimeRestoration {
    /// The process's threads were demoted at `now`, or a try failed.
    pub fn demoted(&mut self, now: Instant) -> RestorationPlan {
        if self.attempts >= RESTORATION_ATTEMPTS {
            self.due = None;
            return RestorationPlan::Exhausted;
        }
        let delay = RESTORATION_DELAY * RESTORATION_BACKOFF.pow(self.attempts);
        self.due = Some(now + delay);
        RestorationPlan::After(delay)
    }

    #[must_use]
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.due
            .filter(|_| !self.running)
            .map(|due| due.saturating_duration_since(now))
    }

    /// Begin the try that is due, answering its number. One try runs at a
    /// time, until [`RealtimeRestoration::finished`].
    pub fn begin(&mut self, now: Instant) -> Option<u32> {
        if self.running || self.due.is_none_or(|due| now < due) {
            return None;
        }
        self.due = None;
        self.running = true;
        self.attempts += 1;
        Some(self.attempts)
    }

    pub fn finished(&mut self, restored: bool, now: Instant) -> Option<RestorationPlan> {
        self.running = false;
        // A demotion during the try has already planned the next one.
        (!restored && self.due.is_none()).then(|| self.demoted(now))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadRestoration {
    /// The thread is realtime again and has blocked since.
    Restored {
        priority: u32,
        rttime_us: u64,
    },
    AlreadyRealtime,
    Gone,
    Failed {
        reason: &'static str,
    },
}

impl ThreadRestoration {
    #[must_use]
    pub const fn settled(self) -> bool {
        !matches!(self, Self::Failed { .. })
    }
}

/// A thread promoted by [`promote_current_thread`] that has not ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PromotedThread {
    role: RealtimeRole,
    tid: u64,
    /// The thread's kernel start time: a thread id can be used again.
    start_ticks: u64,
}

static PROMOTED: Mutex<Vec<PromotedThread>> = Mutex::new(Vec::new());

fn promoted() -> std::sync::MutexGuard<'static, Vec<PromotedThread>> {
    PROMOTED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Forgets a promoted thread as it ends, so its thread id is neither demoted
/// nor promoted once it names another thread.
struct Recorded {
    slot: &'static AtomicI32,
    thread: PromotedThread,
}

impl Drop for Recorded {
    fn drop(&mut self) {
        self.slot.store(0, Ordering::Release);
        promoted().retain(|thread| *thread != self.thread);
    }
}

thread_local! {
    static RECORDED: RefCell<Option<Recorded>> = const { RefCell::new(None) };
}

/// Remember the calling thread, which `slot` already records for demotion,
/// for as long as it lives.
pub(super) fn remember_current_thread(role: RealtimeRole, tid: u64, slot: &'static AtomicI32) {
    let Some(observed) = observe(tid) else {
        return;
    };
    let thread = PromotedThread {
        role,
        tid,
        start_ticks: observed.start_ticks,
    };
    // An earlier record of this thread goes first: it removes its own entry.
    drop(RECORDED.take());
    promoted().push(thread);
    RECORDED.set(Some(Recorded { slot, thread }));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThreadObservation {
    start_ticks: u64,
    /// Asleep, interruptibly or not.
    blocked: bool,
    realtime: bool,
    /// Times the thread blocked, and times it was made to give way.
    switches: (u64, u64),
}

fn observe(tid: u64) -> Option<ThreadObservation> {
    let directory = format!("/proc/self/task/{tid}");
    let switches = fs::read_to_string(format!("{directory}/status")).ok()?;
    let stat = fs::read_to_string(format!("{directory}/stat")).ok()?;
    parse_observation(&stat, &switches)
}

fn parse_observation(stat: &str, status: &str) -> Option<ThreadObservation> {
    let (_, tail) = stat.rsplit_once(')')?;
    let fields = tail.split_whitespace().collect::<Vec<_>>();
    // The fields after `)` start with `state`, field 3 of the line; the start
    // time is field 22 and the scheduling policy field 41.
    let state = *fields.first()?;
    if matches!(state, "Z" | "X") {
        return None;
    }
    let policy = fields.get(38)?.parse::<i32>().ok()?;
    let count = |name: &str| -> Option<u64> {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .trim()
            .parse()
            .ok()
    };
    Some(ThreadObservation {
        start_ticks: fields.get(19)?.parse().ok()?,
        blocked: matches!(state, "S" | "D"),
        realtime: policy == libc::SCHED_RR || policy == libc::SCHED_FIFO,
        switches: (
            count("voluntary_ctxt_switches:")?,
            count("nonvoluntary_ctxt_switches:")?,
        ),
    })
}

/// The system calls a promotion makes, so its decisions can be tested without
/// the right to make a thread realtime.
trait Threads {
    fn observe(&mut self, tid: u64) -> Option<ThreadObservation>;
    fn set_rttime(&mut self, requested_us: u64) -> io::Result<u64>;
    fn demote(&mut self, tid: u64);
    fn look_again(&mut self);
}

struct KernelThreads;

impl Threads for KernelThreads {
    fn observe(&mut self, tid: u64) -> Option<ThreadObservation> {
        observe(tid)
    }

    fn set_rttime(&mut self, requested_us: u64) -> io::Result<u64> {
        apply_rttime_rlimit(requested_us)
    }

    fn demote(&mut self, tid: u64) {
        if let Ok(tid) = libc::pid_t::try_from(tid) {
            demote_thread_to_normal(tid);
        }
    }

    #[allow(clippy::disallowed_methods)]
    fn look_again(&mut self) {
        // sleep: exempt the kernel announces nothing when another thread blocks; its state can only be read again.
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(LOOK_INTERVAL));
    }
}

/// Blocks up to ~1s waiting for the thread to sleep; never call from a frame-critical thread.
#[must_use]
pub fn promote_thread_tid(role: RealtimeRole, tid: u64) -> ThreadRestoration {
    let Some(thread) = promoted()
        .iter()
        .copied()
        .find(|thread| thread.role == role && thread.tid == tid)
    else {
        return ThreadRestoration::Gone;
    };
    let mut transport = SystemRtkitTransport::connect(Path::new(SYSTEM_BUS_SOCKET), RTKIT_TIMEOUT);
    let outcome = promote_thread_tid_with(thread, &mut transport, &mut KernelThreads);
    if matches!(
        outcome,
        ThreadRestoration::Restored { .. } | ThreadRestoration::AlreadyRealtime
    ) {
        rearm_runaway_report(|| {
            observe(tid).is_none_or(|observed| {
                observed.start_ticks != thread.start_ticks || observed.realtime
            })
        });
    }
    outcome
}

#[must_use]
pub fn restore_demoted_threads() -> Vec<(RealtimeRole, ThreadRestoration)> {
    let threads = promoted().clone();
    threads
        .into_iter()
        .map(|thread| (thread.role, promote_thread_tid(thread.role, thread.tid)))
        .collect()
}

/// Reads still_realtime after rearming RUNAWAY_STATE so an unreported prior demotion is caught.
pub(super) fn rearm_runaway_report(still_realtime: impl FnOnce() -> bool) {
    let _ = RUNAWAY_STATE.compare_exchange(
        RUNAWAY_REPORTED,
        RUNAWAY_NONE,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    if !still_realtime() {
        let _ = RUNAWAY_STATE.compare_exchange(
            RUNAWAY_NONE,
            RUNAWAY_DEMOTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

fn rtkit_failure(error: RtkitError) -> ThreadRestoration {
    ThreadRestoration::Failed {
        reason: match error {
            RtkitError::TimedOut => "rtkit_timeout",
            RtkitError::Refused => "rtkit_realtime_refused",
            RtkitError::Protocol => "rtkit_protocol_error",
            RtkitError::Unavailable(reason) => reason,
        },
    }
}

fn promote_thread_tid_with(
    thread: PromotedThread,
    transport: &mut impl RtkitTransport,
    threads: &mut impl Threads,
) -> ThreadRestoration {
    let failed = |reason| ThreadRestoration::Failed { reason };
    let limits = match query_rtkit_limits(transport) {
        Ok(limits) => limits,
        Err(error) => return rtkit_failure(error),
    };
    let (Some(priority), Some(requested_us)) = (
        clamp_realtime_priority(thread.role.target_priority(), limits.max_realtime_priority),
        clamp_rttime_us(limits.rttime_usec_max),
    ) else {
        return failed("rtkit_limits_zero");
    };
    let rttime_us = match threads.set_rttime(requested_us) {
        Ok(rttime_us) if rttime_us > 0 => rttime_us,
        Ok(_) | Err(_) => return failed("rlimit_rttime_failed"),
    };
    let mut looks = 0;
    loop {
        match threads.observe(thread.tid) {
            Some(observed) if observed.start_ticks == thread.start_ticks => {
                if observed.realtime {
                    return ThreadRestoration::AlreadyRealtime;
                }
                if observed.blocked {
                    break;
                }
            }
            Some(_) | None => return ThreadRestoration::Gone,
        }
        looks += 1;
        if looks >= MAX_LOOKS {
            return failed("thread_never_blocked");
        }
        threads.look_again();
    }
    if let Err(error) = request_make_thread_realtime(transport, thread.tid, priority) {
        return rtkit_failure(error);
    }
    // The thread is realtime from here on. Its count starts again when it next
    // wakes, so it is restored once it is known to have slept since.
    let mut first: Option<ThreadObservation> = None;
    for _ in 0..MAX_LOOKS {
        let Some(observed) = threads.observe(thread.tid) else {
            return ThreadRestoration::Gone;
        };
        if observed.start_ticks != thread.start_ticks {
            threads.demote(thread.tid);
            return ThreadRestoration::Gone;
        }
        if !observed.realtime {
            return failed("demoted_again");
        }
        if first.is_some_and(|first| slept_between(first, observed)) {
            return ThreadRestoration::Restored {
                priority,
                rttime_us,
            };
        }
        first.get_or_insert(observed);
        threads.look_again();
    }
    threads.demote(thread.tid);
    failed("thread_never_blocked_realtime")
}

fn slept_between(first: ThreadObservation, later: ThreadObservation) -> bool {
    later.switches.0 > first.switches.0
        || (first.blocked && later.blocked && later.switches == first.switches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realtime::tests::{error_reply, handler_test, prop_reply, ScriptedTransport};
    use std::{collections::VecDeque, rc::Rc, thread};

    const TARGET: PromotedThread = PromotedThread {
        role: RealtimeRole::BrokerKmsLoop,
        tid: 4242,
        start_ticks: 99,
    };
    const RUNNING: ThreadObservation = ThreadObservation {
        start_ticks: 99,
        blocked: false,
        realtime: false,
        switches: (10, 1),
    };
    const BLOCKED: ThreadObservation = ThreadObservation {
        blocked: true,
        ..RUNNING
    };
    const REALTIME_RUNNING: ThreadObservation = ThreadObservation {
        realtime: true,
        ..RUNNING
    };
    const REALTIME_BLOCKED: ThreadObservation = ThreadObservation {
        realtime: true,
        ..BLOCKED
    };

    /// Answers each look in turn, then the last one for ever.
    struct Script {
        looks: VecDeque<Option<ThreadObservation>>,
        demoted: Vec<u64>,
        rttime: Vec<u64>,
        pauses: u32,
    }

    impl Script {
        fn new(looks: &[Option<ThreadObservation>]) -> Self {
            Self {
                looks: looks.iter().copied().collect(),
                demoted: Vec::new(),
                rttime: Vec::new(),
                pauses: 0,
            }
        }
    }

    impl Threads for Script {
        fn observe(&mut self, tid: u64) -> Option<ThreadObservation> {
            assert_eq!(tid, TARGET.tid, "only the target is looked at");
            if self.looks.len() > 1 {
                self.looks.pop_front().expect("a scripted look")
            } else {
                self.looks[0]
            }
        }

        fn set_rttime(&mut self, requested_us: u64) -> io::Result<u64> {
            self.rttime.push(requested_us);
            Ok(requested_us)
        }

        fn demote(&mut self, tid: u64) {
            self.demoted.push(tid);
        }

        fn look_again(&mut self) {
            self.pauses += 1;
        }
    }

    fn rtkit(answer: Result<Message, RtkitError>) -> ScriptedTransport {
        ScriptedTransport::new(
            vec![
                prop_reply(Value::Int32(20)),
                prop_reply(Value::Int32(-15)),
                prop_reply(Value::Int64(200_000)),
                answer,
            ],
            Rc::default(),
        )
    }

    fn granted() -> Result<Message, RtkitError> {
        crate::realtime::tests::empty_reply()
    }

    const RESTORED: ThreadRestoration = ThreadRestoration::Restored {
        priority: 8,
        rttime_us: 200_000,
    };

    #[test]
    fn the_named_thread_is_promoted_while_it_is_blocked() {
        let mut transport = rtkit(granted());
        let mut threads = Script::new(&[
            Some(RUNNING),
            Some(BLOCKED),
            Some(REALTIME_BLOCKED),
            Some(REALTIME_BLOCKED),
        ]);
        assert_eq!(
            promote_thread_tid_with(TARGET, &mut transport, &mut threads),
            RESTORED
        );
        let request = transport.requests.last().expect("a promotion");
        assert_eq!(request.member.as_deref(), Some("MakeThreadRealtime"));
        assert_eq!(request.body, vec![Value::Uint64(4242), Value::Uint32(8)]);
        assert_ne!(current_tid(), TARGET.tid);
        assert_eq!(threads.rttime, [200_000]);
        assert!(threads.demoted.is_empty());
    }

    #[test]
    fn a_thread_that_never_blocks_is_not_promoted() {
        let mut transport = rtkit(granted());
        let mut threads = Script::new(&[Some(RUNNING)]);
        assert_eq!(
            promote_thread_tid_with(TARGET, &mut transport, &mut threads),
            ThreadRestoration::Failed {
                reason: "thread_never_blocked"
            }
        );
        assert_eq!(transport.requests.len(), 3, "only the limits were asked");
        assert_eq!(threads.pauses, MAX_LOOKS - 1);
    }

    #[test]
    fn a_thread_running_on_after_its_promotion_is_demoted_again() {
        let mut transport = rtkit(granted());
        let mut threads = Script::new(&[Some(BLOCKED), Some(REALTIME_RUNNING)]);
        assert_eq!(
            promote_thread_tid_with(TARGET, &mut transport, &mut threads),
            ThreadRestoration::Failed {
                reason: "thread_never_blocked_realtime"
            }
        );
        assert_eq!(threads.demoted, [TARGET.tid]);
    }

    #[test]
    fn a_thread_that_blocked_between_two_looks_is_restored() {
        let mut transport = rtkit(granted());
        let mut threads = Script::new(&[
            Some(BLOCKED),
            Some(REALTIME_RUNNING),
            Some(ThreadObservation {
                switches: (11, 1),
                ..REALTIME_RUNNING
            }),
        ]);
        assert_eq!(
            promote_thread_tid_with(TARGET, &mut transport, &mut threads),
            RESTORED
        );
    }

    #[test]
    fn a_demotion_during_the_try_fails_it() {
        let mut transport = rtkit(granted());
        let mut threads = Script::new(&[Some(BLOCKED), Some(REALTIME_RUNNING), Some(RUNNING)]);
        assert_eq!(
            promote_thread_tid_with(TARGET, &mut transport, &mut threads),
            ThreadRestoration::Failed {
                reason: "demoted_again"
            }
        );
    }

    #[test]
    fn a_thread_id_naming_another_thread_is_left_alone() {
        let other = ThreadObservation {
            start_ticks: 100,
            ..BLOCKED
        };
        for look in [Some(other), None] {
            let mut transport = rtkit(granted());
            let mut threads = Script::new(&[look]);
            assert_eq!(
                promote_thread_tid_with(TARGET, &mut transport, &mut threads),
                ThreadRestoration::Gone
            );
            assert_eq!(transport.requests.len(), 3);
        }
        // Reused between the look and the promotion: taken back.
        let mut transport = rtkit(granted());
        let mut threads = Script::new(&[Some(BLOCKED), Some(other)]);
        assert_eq!(
            promote_thread_tid_with(TARGET, &mut transport, &mut threads),
            ThreadRestoration::Gone
        );
        assert_eq!(threads.demoted, [TARGET.tid]);
    }

    #[test]
    fn a_refusal_has_no_niceness_fallback() {
        let mut transport = rtkit(error_reply("org.freedesktop.DBus.Error.AccessDenied"));
        let mut threads = Script::new(&[Some(BLOCKED)]);
        assert_eq!(
            promote_thread_tid_with(TARGET, &mut transport, &mut threads),
            ThreadRestoration::Failed {
                reason: "rtkit_realtime_refused"
            }
        );
        assert_eq!(
            transport
                .requests
                .iter()
                .filter(|request| request.member.as_deref() != Some("Get"))
                .count(),
            1
        );
    }

    #[test]
    fn tries_back_off_and_stop_at_the_limit() {
        let start = crate::clock::behaviour();
        let mut now = start;
        let mut restoration = RealtimeRestoration::default();
        assert_eq!(restoration.begin(now), None);
        let mut delay = RESTORATION_DELAY;
        for attempt in 1..=RESTORATION_ATTEMPTS {
            assert_eq!(
                restoration.due_in(now),
                (attempt > 1).then_some(delay),
                "try {attempt}"
            );
            if attempt == 1 {
                assert_eq!(restoration.demoted(now), RestorationPlan::After(delay));
            }
            assert_eq!(restoration.begin(now), None, "not yet due");
            now += delay;
            assert_eq!(restoration.begin(now), Some(attempt));
            assert_eq!(restoration.begin(now), None, "one at a time");
            assert_eq!(restoration.due_in(now), None);
            delay *= RESTORATION_BACKOFF;
            assert_eq!(
                restoration.finished(false, now),
                Some(if attempt < RESTORATION_ATTEMPTS {
                    RestorationPlan::After(delay)
                } else {
                    RestorationPlan::Exhausted
                })
            );
        }
        assert_eq!(restoration.due_in(now), None);
        assert_eq!(restoration.begin(now + Duration::from_secs(86_400)), None);
        assert_eq!(restoration.demoted(now), RestorationPlan::Exhausted);
    }

    #[test]
    fn a_later_demotion_takes_the_next_try_not_a_fresh_one() {
        let now = crate::clock::behaviour();
        let mut restoration = RealtimeRestoration::default();
        restoration.demoted(now);
        assert_eq!(restoration.begin(now + RESTORATION_DELAY), Some(1));
        // Demoted again while the try runs: the plan made then stands.
        let plan = restoration.demoted(now + RESTORATION_DELAY);
        assert_eq!(
            plan,
            RestorationPlan::After(RESTORATION_DELAY * RESTORATION_BACKOFF)
        );
        assert_eq!(restoration.finished(true, now + RESTORATION_DELAY), None);
        assert_eq!(
            restoration.due_in(now + RESTORATION_DELAY),
            Some(RESTORATION_DELAY * RESTORATION_BACKOFF)
        );
    }

    #[test]
    fn a_restored_process_reports_its_next_demotion() {
        let _guard = handler_test();
        assert!(install_sigxcpu_handler());
        let demote = || {
            // SAFETY: `raise` signals the calling thread; its unblocked
            // handler runs before `raise` returns.
            assert_eq!(unsafe { libc::raise(libc::SIGXCPU) }, 0);
        };
        demote();
        assert!(take_runaway_demotion());
        demote();
        assert!(!take_runaway_demotion(), "already reported");
        rearm_runaway_report(|| true);
        assert!(!take_runaway_demotion());
        demote();
        assert!(take_runaway_demotion());
        // Demoted between the promotion and the rearming: reported after all.
        rearm_runaway_report(|| false);
        assert!(take_runaway_demotion());
        RUNAWAY_STATE.store(RUNAWAY_NONE, Ordering::Release);
    }

    #[test]
    fn an_ended_thread_is_forgotten() {
        let _guard = handler_test();
        let (tid, slot) = thread::spawn(|| {
            let tid = current_tid();
            let slot = record_realtime_thread(libc::pid_t::try_from(tid).expect("thread id"))
                .expect("free realtime slot");
            remember_current_thread(RealtimeRole::InputThread, tid, slot);
            assert!(promoted().iter().any(|thread| thread.tid == tid));
            (tid, slot)
        })
        .join()
        .expect("worker join");
        assert_eq!(slot.load(Ordering::Acquire), 0);
        assert!(!promoted().iter().any(|thread| thread.tid == tid));
        assert_eq!(
            promote_thread_tid(RealtimeRole::InputThread, tid),
            ThreadRestoration::Gone
        );
    }

    #[test]
    fn observations_read_state_policy_and_switches() {
        let status = "Name:\tx\nvoluntary_ctxt_switches:\t150\nnonvoluntary_ctxt_switches:\t545\n";
        let stat = |state: &str, policy: i32| {
            format!(
                "1234 (a (b) c) {state} 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 30 10 1 0 555 0 0 0 0 0 0 0 \
                 0 0 0 0 0 0 0 0 17 3 0 {policy} 0 0 0\n"
            )
        };
        let observed = parse_observation(&stat("S", libc::SCHED_RR), status);
        assert_eq!(
            observed,
            Some(ThreadObservation {
                start_ticks: 555,
                blocked: true,
                realtime: true,
                switches: (150, 545),
            })
        );
        let observed = parse_observation(&stat("R", 0), status).expect("a running thread");
        assert!(!observed.blocked && !observed.realtime);
        assert_eq!(parse_observation(&stat("Z", 0), status), None);

        // The kernel's own lines, for the one thread known to be running.
        let own = observe(current_tid()).expect("read this thread");
        assert!(!own.blocked && !own.realtime);
        assert_eq!(
            observe(current_tid()).map(|again| again.start_ticks),
            Some(own.start_ticks)
        );
    }
}

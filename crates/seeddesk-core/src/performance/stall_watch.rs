//! One observation inside a long turn or draw, paired with its completion.
//! Normal frames do no procfs or journal I/O. The observer wakes four times
//! a second and reads only an atomic timestamp until a span runs long.

use std::{
    cell::{Cell, OnceCell},
    fs,
    path::Path,
    sync::{
        atomic::{AtomicU64, AtomicU8, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
        Arc,
    },
    thread,
};

use super::{Phase, PHASE_STALL_THRESHOLD};
use crate::clock::measurement_monotonic;

#[derive(Debug, Clone, Copy)]
pub enum Site {
    /// One turn of the broker's event loop, from the end of its wait.
    BrokerLoop,
    /// One answer of the desktop generation.
    DesktopGeneration,
    MutatorDraw,
}

/// Work a stall can be in that no [`Phase`] measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Step {
    /// Attaching a window manager to an application's new X server.
    XServerAttach = 200,
    /// Handing a new X server what its application reads on startup.
    XServerReady,
    /// The desktop generation deciding its answer, encoding it, and sending it.
    Answer,
    Encode,
    Send,
}

const NO_STEP: u8 = 0;

/// The name of the step `code` stands for.
fn step_name(code: u8) -> &'static str {
    const STEPS: [(Step, &str); 5] = [
        (Step::XServerAttach, "x_server_attach"),
        (Step::XServerReady, "x_server_ready"),
        (Step::Answer, "answer"),
        (Step::Encode, "encode"),
        (Step::Send, "send"),
    ];
    if let Some((_, name)) = STEPS.iter().find(|(step, _)| *step as u8 == code) {
        return name;
    }
    code.checked_sub(1)
        .and_then(|index| Phase::ALL.get(usize::from(index)))
        .map_or("unnamed", |phase| phase.name())
}

#[derive(Default)]
struct Observed {
    /// When the watched work began, or zero while there is none.
    active: AtomicU64,
    /// The innermost step the thread is in.
    step: AtomicU8,
}

thread_local! {
    /// What the watch of this thread observes, when it has one.
    static OBSERVED: OnceCell<Arc<Observed>> = const { OnceCell::new() };
}

/// The thread is in one step until this is dropped, and then in the one around it.
#[must_use]
pub struct Entered(Option<u8>);

impl Entered {
    fn enter(code: u8) -> Self {
        Self(OBSERVED.with(|observed| {
            observed
                .get()
                .map(|observed| observed.step.swap(code, Ordering::Relaxed))
        }))
    }

    pub(super) fn phase(phase: Phase) -> Self {
        Self::enter(u8::try_from(phase.index() + 1).unwrap_or(NO_STEP))
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        if let Some(outer) = self.0 {
            OBSERVED.with(|observed| {
                if let Some(observed) = observed.get() {
                    observed.step.store(outer, Ordering::Relaxed);
                }
            });
        }
    }
}

/// Names the step this thread is in for a stall that falls into it.
pub fn step(step: Step) -> Entered {
    Entered::enter(step as u8)
}

pub struct Watch {
    observed: Arc<Observed>,
    completed: SyncSender<Completed>,
    /// The span under way: its beginning, and the thread's counters then.
    open: Cell<Option<(u64, Option<Usage>)>>,
}

struct Completed {
    start: u64,
    end: u64,
    usage: Option<Usage>,
}

#[derive(Debug, Clone, Copy)]
struct Usage {
    cpu_us: u64,
    major_faults: u64,
    blocks_in: u64,
    blocks_out: u64,
    voluntary: u64,
    involuntary: u64,
}

impl Usage {
    fn now() -> Option<Self> {
        // SAFETY: getrusage initializes the writable output on success.
        let mut usage = std::mem::MaybeUninit::uninit();
        if unsafe { libc::getrusage(libc::RUSAGE_THREAD, usage.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: the call succeeded.
        let u = unsafe { usage.assume_init() };
        let micros = |time: libc::timeval| time.tv_sec as u64 * 1_000_000 + time.tv_usec as u64;
        Some(Self {
            cpu_us: micros(u.ru_utime) + micros(u.ru_stime),
            major_faults: u.ru_majflt as u64,
            blocks_in: u.ru_inblock as u64,
            blocks_out: u.ru_oublock as u64,
            voluntary: u.ru_nvcsw as u64,
            involuntary: u.ru_nivcsw as u64,
        })
    }

    fn since(self, start: Self) -> Option<Self> {
        Some(Self {
            cpu_us: self.cpu_us.checked_sub(start.cpu_us)?,
            major_faults: self.major_faults.checked_sub(start.major_faults)?,
            blocks_in: self.blocks_in.checked_sub(start.blocks_in)?,
            blocks_out: self.blocks_out.checked_sub(start.blocks_out)?,
            voluntary: self.voluntary.checked_sub(start.voluntary)?,
            involuntary: self.involuntary.checked_sub(start.involuntary)?,
        })
    }
}

fn now_us() -> u64 {
    measurement_monotonic().as_micros() as u64
}

impl Watch {
    /// Construct once on the measured thread, before any realtime promotion.
    pub fn start(site: Site) -> Option<Self> {
        let task = format!("/proc/self/task/{}", crate::realtime::current_tid());
        let observed = Arc::new(Observed::default());
        let current = Arc::clone(&observed);
        let (completed, receiver) = mpsc::sync_channel::<Completed>(1);
        thread::Builder::new()
            .name("stall-observer".into())
            .spawn(move || observe(site, &task, &current, receiver))
            .ok()?;
        OBSERVED.with(|own| {
            let _ = own.set(Arc::clone(&observed));
        });
        Some(Self {
            observed,
            completed,
            open: Cell::new(None),
        })
    }

    /// Observes the work from here, or from [`Watch::woke`] when that already said it began, until
    /// the span is dropped.
    #[must_use]
    pub fn begin(&self) -> Span<'_> {
        self.woke();
        Span { watch: self }
    }

    /// Says that work begins now which the next span will go on observing: an event loop's wait
    /// ended and its callbacks run before the loop can begin a span of its own.
    pub fn woke(&self) {
        if self.open.get().is_none() {
            let start = now_us();
            self.open.set(Some((start, Usage::now())));
            self.observed.active.store(start, Ordering::Release);
        }
    }

    /// The innermost step being observed now, or none while nothing is.
    #[must_use]
    pub fn observing(&self) -> Option<&'static str> {
        (self.observed.active.load(Ordering::Acquire) != 0)
            .then(|| step_name(self.observed.step.load(Ordering::Relaxed)))
    }

    fn close(&self) {
        self.observed.active.store(0, Ordering::Release);
        let Some((start, usage)) = self.open.take() else {
            return;
        };
        let end = now_us();
        if end.saturating_sub(start) >= PHASE_STALL_THRESHOLD.as_micros() as u64 {
            let usage = usage.and_then(|first| Usage::now()?.since(first));
            let _ = self.completed.try_send(Completed { start, end, usage });
        }
    }
}

fn observe(site: Site, task: &str, current: &Observed, receiver: mpsc::Receiver<Completed>) {
    let task = Path::new(task);
    let mut sample: Option<Sample> = None;
    loop {
        match receiver.recv_timeout(PHASE_STALL_THRESHOLD / 4) {
            Ok(span) => {
                let matching = sample.as_ref().filter(|s| s.start == span.start);
                let evidence = matching.map_or_else(
                    || "sample=unavailable".into(),
                    |s| s.evidence(task, span.end),
                );
                let usage = match span.usage {
                    Some(u) => format!(
                        "cpu_us={} major_faults={} blocks_in={} blocks_out={} voluntary={} involuntary={}",
                        u.cpu_us, u.major_faults, u.blocks_in, u.blocks_out, u.voluntary, u.involuntary
                    ),
                    None => "usage=unavailable".into(),
                };
                let line = format!(
                    "thread_stalled site={site:?} start_us={} elapsed_us={} {usage} {evidence} {}",
                    span.start,
                    span.end - span.start,
                    machine_load(Path::new("/proc"))
                );
                if crate::diagnostics::journal_message(&line, 4).is_err() {
                    eprintln!("{line}");
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let start = current.active.load(Ordering::Acquire);
                if start != 0
                    && sample.as_ref().is_none_or(|s| s.start != start)
                    && now_us().saturating_sub(start)
                        >= (PHASE_STALL_THRESHOLD / 4).as_micros() as u64
                {
                    let step = step_name(current.step.load(Ordering::Relaxed));
                    let observed = Sample::read(task, start, step);
                    if current.active.load(Ordering::Acquire) == start {
                        sample = Some(observed);
                    }
                }
            }
        }
    }
}

pub struct Span<'a> {
    watch: &'a Watch,
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        self.watch.close();
    }
}

struct Sample {
    start: u64,
    at: u64,
    step: &'static str,
    state: &'static str,
    wait: &'static str,
    queued_ns: Option<u64>,
}

// A task's comm can contain parentheses, whitespace and arbitrary bytes.
// Neither that text nor a raw kernel symbol can enter the record.
fn task_state(stat: &[u8]) -> &'static str {
    match stat
        .rsplit(|&byte| byte == b')')
        .next()
        .and_then(|tail| tail.get(1))
    {
        Some(b'D') => "uninterruptible",
        Some(b'R') => "runnable",
        Some(b'S') => "sleeping",
        _ => "unknown",
    }
}

fn wait_kind(wchan: &str) -> &'static str {
    match wchan.trim() {
        "" | "0" => "unknown",
        name if name.contains("kernfs") => "kernfs",
        name if name.contains("futex") => "futex",
        name if name.contains("folio") || name.contains("page") => "page",
        name if name.contains("io_schedule") || name.contains("blk_") => "io",
        name if name.contains("pipe") => "pipe",
        name if name.contains("poll") => "poll",
        name if name.contains("jbd2") || name.contains("ext4") => "filesystem",
        name if name.contains("unix_") || name.contains("sock") || name.contains("skb") => "socket",
        name if name.contains("rtnl") => "network_lock",
        name if name.contains("mutex") || name.contains("rwsem") => "kernel_lock",
        name if name.contains("nanosleep") => "timer",
        _ => "other",
    }
}

/// How short of memory, disk and processor time the machine was as the stall ended: the share of
/// the last ten seconds in which some, or all, work waited for each, in percent.
fn machine_load(proc: &Path) -> String {
    let waited = |resource: &str, whom: &str| {
        fs::read_to_string(proc.join("pressure").join(resource))
            .ok()
            .and_then(|text| {
                let line = text.lines().find_map(|line| line.strip_prefix(whom))?;
                let share = line.trim().strip_prefix("avg10=")?.split(' ').next()?;
                share.parse::<f32>().ok()
            })
            .map_or_else(|| "unavailable".to_owned(), |share| format!("{share:.1}"))
    };
    let available = fs::read_to_string(proc.join("meminfo"))
        .ok()
        .and_then(|text| {
            let line = text
                .lines()
                .find_map(|line| line.strip_prefix("MemAvailable:"))?;
            line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()
        })
        .map_or_else(|| "unavailable".to_owned(), |kib| (kib / 1024).to_string());
    format!(
        "memory_some={} memory_full={} io_some={} io_full={} cpu_some={} memory_available_mib={available}",
        waited("memory", "some"),
        waited("memory", "full"),
        waited("io", "some"),
        waited("io", "full"),
        waited("cpu", "some"),
    )
}

fn queued_ns(task: &Path) -> Option<u64> {
    let line = fs::read_to_string(task.join("schedstat")).ok()?;
    let mut fields = line.split_ascii_whitespace();
    if fields.next()?.parse::<u64>().ok()? == 0 {
        return None;
    }
    fields.next()?.parse().ok()
}

impl Sample {
    fn read(task: &Path, start: u64, step: &'static str) -> Self {
        Self {
            start,
            step,
            at: now_us(),
            state: task_state(&fs::read(task.join("stat")).unwrap_or_default()),
            wait: wait_kind(&fs::read_to_string(task.join("wchan")).unwrap_or_default()),
            queued_ns: queued_ns(task),
        }
    }

    // Delay belongs to the sampled window. A runnable thread may only be
    // charged on resumption, and the observer may itself have run late.
    fn evidence(&self, task: &Path, end: u64) -> String {
        let queue = self
            .queued_ns
            .and_then(|first| queued_ns(task)?.checked_sub(first))
            .map_or_else(|| "unavailable".to_owned(), |value| value.to_string());
        format!(
            "offset_us={} step={} state={} wait={} runqueue_ns={queue} after_end_us={}",
            self.at.saturating_sub(self.start),
            self.step,
            self.state,
            self.wait,
            now_us().saturating_sub(end)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_counters_belong_to_one_span_and_must_not_go_backwards() {
        let before = Usage {
            cpu_us: 15,
            major_faults: 6,
            blocks_in: 20,
            blocks_out: 3,
            voluntary: 2,
            involuntary: 1,
        };
        let after = Usage {
            cpu_us: 21,
            major_faults: 7,
            blocks_in: 32,
            voluntary: 3,
            ..before
        };
        let delta = after.since(before).unwrap();
        assert_eq!(
            (
                delta.cpu_us,
                delta.major_faults,
                delta.blocks_in,
                delta.blocks_out,
                delta.voluntary,
                delta.involuntary
            ),
            (6, 1, 12, 0, 1, 0)
        );
        assert!(before.since(after).is_none());
    }

    #[test]
    fn evidence_contains_only_known_classes_and_deltas_for_the_observed_window() {
        let dir = tempfile::tempdir().unwrap();
        let task = dir.path();
        let put =
            |name: &str, text: &str| seeddesk_atomic_file::write(task.join(name), text).unwrap();
        put("stat", "1 (private) R ) D 1 2");
        put("wchan", "private_symbol");
        put("schedstat", "120 300 3");
        let sample = Sample::read(task, 0, "x_server_ready");
        put("schedstat", "121 902 4");
        let evidence = sample.evidence(task, 0);
        assert!(evidence
            .contains("step=x_server_ready state=uninterruptible wait=other runqueue_ns=602"));
        assert!(!evidence.contains("private"));
        for invalid in ["0 0 0", "122 299 5", "unavailable"] {
            put("schedstat", invalid);
            assert!(sample.evidence(task, 0).contains("runqueue_ns=unavailable"));
        }
        assert_eq!(task_state(b"2 (\xff) R 0"), "runnable");
        assert_eq!(wait_kind("io_schedule\n"), "io");
        assert_eq!(wait_kind("folio_wait_bit_common"), "page");
        assert_eq!(wait_kind("0"), "unknown");
        assert_eq!(wait_kind("do_poll.constprop.0"), "poll");
        assert_eq!(wait_kind("jbd2_log_wait_commit"), "filesystem");
        assert_eq!(wait_kind("unix_stream_data_wait"), "socket");
        assert_eq!(wait_kind("rtnl_lock"), "network_lock");
    }

    #[test]
    fn the_machines_load_is_read_whole_or_said_to_be_unavailable() {
        let proc = tempfile::tempdir().unwrap();
        assert_eq!(
            machine_load(proc.path()),
            "memory_some=unavailable memory_full=unavailable io_some=unavailable \
             io_full=unavailable cpu_some=unavailable memory_available_mib=unavailable"
        );
        let pressure = proc.path().join("pressure");
        fs::create_dir(&pressure).unwrap();
        for (name, some, full) in [
            ("memory", "5.23", "4.27"),
            ("io", "14.62", "10.13"),
            ("cpu", "6.61", "0.00"),
        ] {
            seeddesk_atomic_file::write(
                pressure.join(name),
                format!(
                    "some avg10={some} avg60=1.00 avg300=2.00 total=3\nfull avg10={full} avg60=1.00 avg300=2.00 total=3\n"
                ),
            )
            .unwrap();
        }
        seeddesk_atomic_file::write(
            proc.path().join("meminfo"),
            "MemTotal:       96153104 kB\nMemAvailable:   31338084 kB\n",
        )
        .unwrap();
        assert_eq!(
            machine_load(proc.path()),
            "memory_some=5.2 memory_full=4.3 io_some=14.6 io_full=10.1 cpu_some=6.6 \
             memory_available_mib=30603"
        );
    }

    #[test]
    fn a_span_goes_on_from_the_wake_before_it_and_names_the_innermost_step() {
        let watch = Watch::start(Site::BrokerLoop).expect("the observer starts");
        assert_eq!(watch.observing(), None);
        watch.woke();
        let began = watch.open.get().expect("the wake began the observation").0;
        {
            let _turn = watch.begin();
            assert_eq!(watch.open.get().unwrap().0, began);
            assert_eq!(watch.observing(), Some("unnamed"));
            let _measured = crate::performance::span(Phase::ActionHandle);
            assert_eq!(watch.observing(), Some("action_handle"));
            {
                let _ready = step(Step::XServerReady);
                assert_eq!(watch.observing(), Some("x_server_ready"));
            }
            assert_eq!(watch.observing(), Some("action_handle"));
        }
        assert_eq!(watch.observing(), None);
        assert!(watch.open.get().is_none());
    }

    /// A thread no watch observes pays for no step, and cannot disturb one that is observed.
    #[test]
    fn steps_belong_to_the_watched_thread() {
        let watch = Watch::start(Site::BrokerLoop).expect("the observer starts");
        let _turn = watch.begin();
        std::thread::spawn(|| drop(step(Step::Send)))
            .join()
            .unwrap();
        assert_eq!(watch.observing(), Some("unnamed"));
        for phase in Phase::ALL {
            let _phase = Entered::phase(phase);
            assert_eq!(watch.observing(), Some(phase.name()));
        }
    }
}

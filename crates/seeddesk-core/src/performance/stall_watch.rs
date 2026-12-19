//! One observation inside a long turn or draw, paired with its completion.
//! Normal frames do no procfs or journal I/O. The observer wakes four times
//! a second and reads only an atomic timestamp until a span runs long.

use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
        Arc,
    },
    thread,
};

use super::PHASE_STALL_THRESHOLD;
use crate::clock::measurement_monotonic;

#[derive(Debug, Clone, Copy)]
pub enum Site {
    BrokerAfterDispatch,
    MutatorDraw,
}

pub struct Watch {
    active: Arc<AtomicU64>,
    completed: SyncSender<Completed>,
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
        let active = Arc::new(AtomicU64::new(0));
        let current = active.clone();
        let (completed, receiver) = mpsc::sync_channel::<Completed>(1);
        thread::Builder::new()
            .name("stall-observer".into())
            .spawn(move || observe(site, &task, &current, receiver))
            .ok()?;
        Some(Self { active, completed })
    }

    #[must_use]
    pub fn begin(&self) -> Span<'_> {
        let usage = Usage::now();
        let start = now_us();
        self.active.store(start, Ordering::Release);
        Span {
            watch: self,
            start,
            usage,
        }
    }
}

fn observe(site: Site, task: &str, current: &AtomicU64, receiver: mpsc::Receiver<Completed>) {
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
                    "thread_stalled site={site:?} start_us={} elapsed_us={} {usage} {evidence}",
                    span.start,
                    span.end - span.start
                );
                let _ = crate::diagnostics::journal_message(&line, 4);
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let start = current.load(Ordering::Acquire);
                if start != 0
                    && sample.as_ref().is_none_or(|s| s.start != start)
                    && now_us().saturating_sub(start)
                        >= (PHASE_STALL_THRESHOLD / 4).as_micros() as u64
                {
                    let observed = Sample::read(task, start);
                    if current.load(Ordering::Acquire) == start {
                        sample = Some(observed);
                    }
                }
            }
        }
    }
}

pub struct Span<'a> {
    watch: &'a Watch,
    start: u64,
    usage: Option<Usage>,
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        self.watch.active.store(0, Ordering::Release);
        let end = now_us();
        if end.saturating_sub(self.start) >= PHASE_STALL_THRESHOLD.as_micros() as u64 {
            let usage = self.usage.and_then(|first| Usage::now()?.since(first));
            let _ = self.watch.completed.try_send(Completed {
                start: self.start,
                end,
                usage,
            });
        }
    }
}

struct Sample {
    start: u64,
    at: u64,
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
        _ => "other",
    }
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
    fn read(task: &Path, start: u64) -> Self {
        Self {
            start,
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
            "offset_us={} state={} wait={} runqueue_ns={queue} after_end_us={}",
            self.at.saturating_sub(self.start),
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
        let sample = Sample::read(task, 0);
        put("schedstat", "121 902 4");
        let evidence = sample.evidence(task, 0);
        assert!(evidence.contains("state=uninterruptible wait=other runqueue_ns=602"));
        assert!(!evidence.contains("private"));
        for invalid in ["0 0 0", "122 299 5", "unavailable"] {
            put("schedstat", invalid);
            assert!(sample.evidence(task, 0).contains("runqueue_ns=unavailable"));
        }
        assert_eq!(task_state(b"2 (\xff) R 0"), "runnable");
        assert_eq!(wait_kind("io_schedule\n"), "io");
        assert_eq!(wait_kind("folio_wait_bit_common"), "page");
        assert_eq!(wait_kind("0"), "unknown");
    }
}

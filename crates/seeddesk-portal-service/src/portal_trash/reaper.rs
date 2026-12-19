//! Read-only process-death evidence, never authority for a file operation.
//!
//! The broker starts the generation with `session_command`, a plain account
//! child which inherits its PID namespace. Thus authenticated peer PIDs use
//! this process's PID namespace too. A procfs mount can still expose an outer
//! namespace; require its kernel NSpid record to describe only this namespace.
//! If that placement changes, this source assumption must be revisited.

use seeddesk_core::clock::Watchdog;
use seeddesk_wait::Process;
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc, LazyLock,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_HELPERS: usize = 8;
const MAX_RECORD: u64 = 16 * 1024;
const INSPECTION: Watchdog = Watchdog::named("portal_trash.helper_inspection");
static BUSY: LazyLock<Arc<AtomicBool>> = LazyLock::new(|| Arc::new(AtomicBool::new(false)));

/// A broker-authenticated peer birth, obtained before starting observation.
/// Numeric IDs supplied by an application are not admissible evidence here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Helper {
    pub pid: u32,
    pub start_ticks: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeResult {
    Ended(Helper),
    Live,
    Unknown,
}

// Retained by both batch and worker so neither an unconsumed batch nor a hung procfs syscall admits
// another probe thread.
struct Permit(Arc<AtomicBool>);

impl Permit {
    fn acquire(busy: &Arc<AtomicBool>) -> io::Result<Arc<Self>> {
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        Ok(Arc::new(Self(Arc::clone(busy))))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct Batch {
    answer: Option<Receiver<Vec<Helper>>>,
    permit: Option<Arc<Permit>>,
}

impl Batch {
    /// Consume at most one answer, without waiting. Empty means no exact death
    /// proof, including when a worker unwound; it never means every helper died.
    pub fn poll(&mut self) -> Option<Vec<Helper>> {
        let result = match self.answer.as_ref()?.try_recv() {
            Ok(ended) => ended,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Vec::new(),
        };
        self.answer = None;
        self.permit = None;
        Some(result)
    }
}

/// One finite pass, off the generation loop. There is no wait for a helper to
/// die and no retry. A kernel syscall which fails to return retains the sole
/// permit; it cannot create a succession of abandoned probe threads.
pub fn start(helpers: Vec<Helper>) -> io::Result<Batch> {
    validate(&helpers)?;
    let permit = Permit::acquire(&BUSY)?;
    let worker_permit = Arc::clone(&permit);
    let (send, answer) = mpsc::channel();
    thread::Builder::new()
        .name("trash-helper-observer".into())
        .spawn(move || {
            let _permit = worker_permit;
            let mut evidence = KernelEvidence {
                deadline: INSPECTION.deadline(Duration::from_secs(2)),
            };
            let ended = observe(&helpers, &mut evidence);
            let _ = send.send(ended);
        })?;
    Ok(Batch {
        answer: Some(answer),
        permit: Some(permit),
    })
}

fn validate(helpers: &[Helper]) -> io::Result<()> {
    if helpers.is_empty()
        || helpers.len() > MAX_HELPERS
        || helpers.iter().enumerate().any(|(index, helper)| {
            helper.pid == 0
                || helper.pid > i32::MAX as u32
                || helper.start_ticks == 0
                || helpers[..index].contains(helper)
        })
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    Ok(())
}

trait Evidence {
    type Pin;
    fn expired(&self) -> bool;
    fn same_namespace(&mut self) -> io::Result<bool>;
    fn birth(&mut self, pid: u32) -> io::Result<Helper>;
    fn pin(&mut self, pid: u32) -> io::Result<Option<Self::Pin>>;
    fn ended(&mut self, pin: &Self::Pin) -> io::Result<bool>;
}

fn probe(helper: Helper, evidence: &mut impl Evidence) -> ProbeResult {
    use ProbeResult::*;
    if validate(&[helper]).is_err() || !confirmed_namespace(evidence) {
        return Unknown;
    }
    let pin = match evidence.pin(helper.pid) {
        Ok(Some(pin)) => pin,
        // pin() maps only ESRCH to None; Linux retains the TGID until all threads exit
        // (delay_group_leader), so ESRCH in this namespace proves the helper ended.
        Ok(None) if confirmed_namespace(evidence) => return Ended(helper),
        Ok(None) | Err(_) => return Unknown,
    };
    // Authentication predates this pin. It can name the authenticated process
    // or a later reuse, never a predecessor. Check the birth while retaining
    // the pin; a reused PID or an unreadable proc record proves nothing here.
    if evidence.expired() || evidence.birth(helper.pid).ok() != Some(helper) {
        return Unknown;
    }
    let ended = evidence.ended(&pin);
    if evidence.expired() {
        return Unknown;
    }
    match ended {
        Ok(true) if confirmed_namespace(evidence) => Ended(helper),
        Ok(false) => Live,
        Ok(true) | Err(_) => Unknown,
    }
}

fn confirmed_namespace(evidence: &mut impl Evidence) -> bool {
    !evidence.expired() && matches!(evidence.same_namespace(), Ok(true)) && !evidence.expired()
}

fn observe(helpers: &[Helper], evidence: &mut impl Evidence) -> Vec<Helper> {
    helpers
        .iter()
        .filter_map(|helper| match probe(*helper, evidence) {
            ProbeResult::Ended(exact) => Some(exact),
            ProbeResult::Live | ProbeResult::Unknown => None,
        })
        .collect()
}

struct KernelEvidence {
    deadline: Instant,
}

impl Evidence for KernelEvidence {
    type Pin = Process;
    fn expired(&self) -> bool {
        INSPECTION.expired(self.deadline)
    }
    fn same_namespace(&mut self) -> io::Result<bool> {
        Ok(same_proc_namespace(
            &read_record("/proc/self/status")?,
            std::process::id(),
        ))
    }
    fn birth(&mut self, pid: u32) -> io::Result<Helper> {
        parse_birth(&read_record(&format!("/proc/{pid}/stat"))?)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
    }
    fn pin(&mut self, pid: u32) -> io::Result<Option<Self::Pin>> {
        Process::pin(pid)
    }
    fn ended(&mut self, pin: &Self::Pin) -> io::Result<bool> {
        pin.ended()
    }
}

fn read_record(path: &str) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    // The NSpid and stat parsers only admit kernel procfs evidence, never an
    // ordinary file mounted over a record in this filesystem view.
    let mut filesystem = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: file is live and filesystem points to a complete output buffer.
    if unsafe { libc::fstatfs(file.as_raw_fd(), filesystem.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful fstatfs initialized the complete buffer.
    if unsafe { filesystem.assume_init() }.f_type != libc::PROC_SUPER_MAGIC {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(bytes)
}

fn same_proc_namespace(status: &[u8], pid: u32) -> bool {
    let mut records = status
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"NSpid:"));
    let Some(record) = records.next().and_then(|row| std::str::from_utf8(row).ok()) else {
        return false;
    };
    let mut pids = record.split_whitespace();
    pid != 0
        && pids.next().and_then(|value| value.parse::<u32>().ok()) == Some(pid)
        && pids.next().is_none()
        && records.next().is_none()
}

fn parse_birth(stat: &[u8]) -> Option<Helper> {
    let first_space = stat.iter().position(|byte| *byte == b' ')?;
    let pid = std::str::from_utf8(&stat[..first_space])
        .ok()?
        .parse()
        .ok()?;
    if stat.get(first_space + 1) != Some(&b'(') {
        return None;
    }
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let tail = std::str::from_utf8(stat.get(end + 1..)?).ok()?;
    let mut fields = tail.split_whitespace();
    if fields.next()?.len() != 1 {
        return None;
    }
    let start_ticks = fields.nth(18)?.parse().ok()?;
    let helper = Helper { pid, start_ticks };
    validate(&[helper]).ok()?;
    Some(helper)
}

#[cfg(test)]
#[path = "reaper_tests.rs"]
mod tests;

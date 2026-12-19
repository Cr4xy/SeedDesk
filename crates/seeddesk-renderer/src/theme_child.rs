//! A repository theme's materials and emblems, compiled, checked and drawn
//! in a short-lived child process of the render daemon.
//!
//! SeedDesk's stability guarantee says theme content must not be able to
//! end the render daemon. Compiling WGSL with naga and rasterizing SVG run
//! SeedDesk's own code on the content, which content can make panic,
//! recurse past its stack or allocate without end. So the daemon reads,
//! checks and plans a repository theme's files itself and hands the rest to
//! a child started from its own binary (`/proc/self/exe`, which names this
//! very build even once the file is replaced, so request and answer need no
//! version), run with [`PREPARE_THEME_ARGUMENT`] under kernel limits on its
//! address space ([`CHILD_ADDRESS_SPACE_BYTES`]) and processor time
//! ([`CHILD_CPU_SECONDS`]), on one thread of
//! [`THEME_PREPARATION_STACK_BYTES`]. A child that crashes, panics, overruns
//! its stack or hits a limit refuses the theme as any refused theme is
//! refused; the daemon keeps running.
//!
//! The child is not a sandbox: theme content cannot run code in it, and the
//! daemon trusts its answer as it trusts its own compile threads. It
//! contains crashes and exhaustion, for the desktop's stability.
//!
//! The child reads its request from a memfd on its standard input, writes
//! its answer into a second memfd it holds by number and its standard error
//! into a third, inherits nothing else, and waits on no pipe, socket, file
//! system, lock or other process: it computes, which the processor-time
//! limit ends, allocates, which the address-space limit ends, or exits. The
//! daemon's wait ends on its pidfd, on a newer request, or on the daemon's
//! stop, and the child dies with the thread that started it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{ensure, Context, Result};
use seeddesk_render::theme_bundle::preparation::{
    decode_request, encode_answer, encode_request, prepare_in_child, read_answer, AnswerLimits,
    ContentAnswer, ContentRequest, ContentWork, ThemeContentPreparer, VulkanShaderFacts,
    THEME_PREPARATION_STACK_BYTES,
};
use seeddesk_tool_sandbox::Resource;
use seeddesk_wait::{Flag, Interest, Wake};

/// The argument that runs `seeddesk-renderer` as a theme preparation child,
/// followed by the number of the descriptor it writes its answer into.
pub const PREPARE_THEME_ARGUMENT: &str = "--seeddesk-prepare-theme";

/// The address space a preparation child may map: an allocation past it
/// fails, and the child aborts.
pub const CHILD_ADDRESS_SPACE_BYTES: u64 = 512 * 1024 * 1024;

/// The processor time a preparation child may use, its own, not wall-clock
/// time: the kernel ends it with `SIGKILL` once it is used. Load stretches
/// how long that takes, not how much it may use.
pub const CHILD_CPU_SECONDS: u64 = 10;

const STDERR_EXCERPT_BYTES: u64 = 4 * 1024;

/// `close_range`'s flag to mark descriptors close-on-exec.
const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;

/// What ends a preparation child's wait besides its own end: a newer
/// request than `seq` (`latest` moved on and `superseded` woke), or the
/// daemon's stop.
pub(crate) struct ChildWait<'a> {
    pub(crate) superseded: &'a Wake,
    pub(crate) stop: &'a Flag,
    pub(crate) latest: &'a AtomicU64,
    pub(crate) seq: u64,
    #[cfg(test)]
    pub(crate) ends: Option<std::sync::mpsc::Sender<ChildEvent>>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildEvent {
    Started {
        pid: u32,
    },
    Ended {
        pid: u32,
        signal: Option<i32>,
        code: Option<i32>,
    },
}

/// A preparation given up because a newer request or the daemon's stop
/// ended its child: it answers nothing.
#[derive(Debug)]
pub(crate) struct Abandoned;

impl std::fmt::Display for Abandoned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the preparation was given up for a newer request")
    }
}

impl std::error::Error for Abandoned {}

/// Which of the test binary's children a test starts in place of the
/// renderer's preparation mode.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TestChild {
    /// Prepares as the renderer does and reports what it ran on stderr.
    #[default]
    Serve,
    /// Waits in `pause()`, using no processor time, until it is killed.
    Block,
    Abort,
    Panic,
    /// Sends itself `SIGKILL`, as the kernel does at the processor-time limit.
    KillSelf,
    /// Asks for twice the address-space limit in one allocation.
    HugeAllocation,
    /// Answers a shader text of 1 MiB and one byte.
    OversizedText,
    /// Exits 0 with half its answer written.
    CutOff,
    /// Writes its limits, descriptors and environment as its answer.
    Limits,
    /// Spins until the processor-time limit ends it.
    Spin,
}

#[cfg(test)]
impl TestChild {
    const ALL: [Self; 10] = [
        Self::Serve,
        Self::Block,
        Self::Abort,
        Self::Panic,
        Self::KillSelf,
        Self::HugeAllocation,
        Self::OversizedText,
        Self::CutOff,
        Self::Limits,
        Self::Spin,
    ];

    fn word(self) -> String {
        format!("{self:?}")
    }

    fn named(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.word() == word)
    }
}

pub(crate) struct ChildPreparer<'a> {
    pub(crate) wait: ChildWait<'a>,
    pub(crate) vulkan: Option<VulkanShaderFacts>,
    pub(crate) cpu_seconds: u64,
    #[cfg(test)]
    pub(crate) mode: TestChild,
}

impl ThemeContentPreparer for ChildPreparer<'_> {
    fn prepare_content(&self, request: &ContentRequest) -> Result<ContentAnswer> {
        let limits = AnswerLimits::new(request);
        let max = limits.max_answer_bytes();
        let ran = run_child(
            &encode_request(request)?,
            max,
            self.cpu_seconds,
            &self.wait,
            #[cfg(test)]
            self.mode,
        )?;
        let answer = ran
            .answer(max)
            .and_then(|bytes| read_answer(&bytes, &limits));
        match answer {
            Ok(answer) if ran.status.success() => Ok(answer),
            Ok(_) => Err(ran.failure(describe(ran.status))),
            Err(error) if ran.status.success() => Err(ran.failure(format!(
                "its preparation answered what was refused: {error:#}"
            ))),
            Err(_) => Err(ran.failure(describe(ran.status))),
        }
    }

    fn vulkan_shader_facts(&self) -> Option<VulkanShaderFacts> {
        self.vulkan
    }
}

fn describe(status: ExitStatus) -> String {
    match (status.signal(), status.code()) {
        (Some(signal), _) => format!("its preparation ended by signal {signal}"),
        (None, Some(code)) => format!("its preparation exited with status {code}"),
        (None, None) => "its preparation ended".to_owned(),
    }
}

pub(crate) struct ChildRun {
    pub(crate) status: ExitStatus,
    answer: File,
    stderr: File,
}

impl ChildRun {
    /// The answer, refused unread when its memfd holds more than `max`.
    pub(crate) fn answer(&self, max: u64) -> Result<Vec<u8>> {
        let length = self.answer.metadata()?.len();
        ensure!(
            length <= max,
            "the answer of {length} bytes exceeds the {max} it may hold"
        );
        let mut bytes = vec![0; length as usize];
        self.answer
            .read_exact_at(&mut bytes, 0)
            .context("the answer cannot be read")?;
        Ok(bytes)
    }

    pub(crate) fn stderr_excerpt(&self) -> String {
        let length = self
            .stderr
            .metadata()
            .map_or(0, |metadata| metadata.len().min(STDERR_EXCERPT_BYTES));
        let mut bytes = vec![0; length as usize];
        if self.stderr.read_exact_at(&mut bytes, 0).is_err() {
            return String::new();
        }
        String::from_utf8_lossy(&bytes).trim().to_owned()
    }

    /// A refusal for `how` the child ended, carrying what it wrote to its
    /// standard error, so a crash message reaches the journal with it.
    fn failure(&self, how: String) -> anyhow::Error {
        let written = self.stderr_excerpt();
        if written.is_empty() {
            anyhow::anyhow!("{how}")
        } else {
            anyhow::anyhow!("{how}; it wrote: {written}")
        }
    }
}

fn memfd(name: &std::ffi::CStr) -> Result<File> {
    let fd: OwnedFd = rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC)
        .context("the preparation's memory file cannot be made")?;
    Ok(File::from(fd))
}

/// Owns a started child: kills its process group and reaps it unless it
/// was reaped already.
struct Started(Option<Child>);

impl Started {
    fn child(&self) -> &Child {
        self.0.as_ref().expect("a started preparation child")
    }

    fn kill_and_reap(&mut self) -> Option<ExitStatus> {
        let mut child = self.0.take()?;
        // SAFETY: the child called setsid, so its PID names its process
        // group; it is unreaped, so neither can have been reused.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = child.kill();
        child.wait().ok()
    }

    fn reap(&mut self) -> Result<ExitStatus> {
        let mut child = self.0.take().expect("a started preparation child");
        child.wait().context("the preparation cannot be reaped")
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

/// Runs a preparation child capped at `cpu_seconds` CPU time and `file_bytes` file size; returns
/// `Abandoned` and kills it if superseded by a newer `wait.seq` or daemon stop.
pub(crate) fn run_child(
    request: &[u8],
    file_bytes: u64,
    cpu_seconds: u64,
    wait: &ChildWait<'_>,
    #[cfg(test)] mode: TestChild,
) -> Result<ChildRun> {
    let mut input = memfd(c"seeddesk-theme-request")?;
    input
        .write_all(request)
        .and_then(|()| input.seek(SeekFrom::Start(0)).map(drop))
        .context("the preparation's request cannot be written")?;
    let answer = memfd(c"seeddesk-theme-answer")?;
    let stderr = memfd(c"seeddesk-theme-stderr")?;
    let answer_fd = answer.as_raw_fd();

    let mut command = Command::new("/proc/self/exe");
    #[cfg(not(test))]
    command
        .arg(PREPARE_THEME_ARGUMENT)
        .arg(answer_fd.to_string());
    // The test binary is the child: one test function that does nothing as
    // an ordinary test finds its mode and its answer in its environment.
    #[cfg(test)]
    command
        .args([
            "--exact",
            "theme_child::tests::preparation_child",
            "--nocapture",
        ])
        .env(tests::MODE_ENV, mode.word())
        .env(tests::ANSWER_ENV, answer_fd.to_string());
    command
        // Every allocation of the work thread then comes from glibc's main
        // heap. A thread's own arena maps 128 MiB of address space for a
        // moment and keeps 64 MiB, which the limit would count as the
        // theme's.
        .env("MALLOC_ARENA_MAX", "1")
        .stdin(Stdio::from(input))
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            stderr
                .try_clone()
                .context("the preparation's error file cannot be shared")?,
        ));
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe calls run between fork and exec, on
    // integers captured by value; nothing is allocated there.
    unsafe {
        command.pre_exec(move || {
            // Dies with the thread that started it, also when the daemon
            // aborts, and is killed with its process group.
            if libc::setsid() == -1
                || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                || libc::getppid() != parent
            {
                return Err(std::io::Error::last_os_error());
            }
            // Inherits nothing but its standard descriptors and the answer.
            if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, CLOSE_RANGE_CLOEXEC) < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ENOSYS) {
                    return Err(error);
                }
            }
            let flags = libc::fcntl(answer_fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(answer_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    seeddesk_tool_sandbox::limit_command(
        &mut command,
        &[
            (Resource::AddressSpace, CHILD_ADDRESS_SPACE_BYTES),
            (Resource::Cpu, cpu_seconds),
            (Resource::FileSize, file_bytes),
            (Resource::CoreDump, 0),
        ],
    );
    let child = seeddesk_core::descriptor_limit::for_child(&mut command)
        .spawn()
        .context("its preparation could not start")?;
    let mut started = Started(Some(child));
    let pid = started.child().id();
    #[cfg(test)]
    if let Some(ends) = &wait.ends {
        let _ = ends.send(ChildEvent::Started { pid });
    }
    let process = seeddesk_wait::Process::of_child(started.child())
        .context("the preparation cannot be watched")?;
    let abandoned = loop {
        let watched = [
            (wait.stop.as_fd(), Interest::Readable),
            (wait.superseded.as_fd(), Interest::Readable),
            (process.as_fd(), Interest::Readable),
        ];
        match seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever)
            .context("the preparation cannot be waited for")?
        {
            Some(0) => break true,
            Some(1) => {
                // Cleared before `latest` is read, so a later request's wake
                // is not lost; the request's own wake ends nothing.
                wait.superseded.clear()?;
                if wait.latest.load(Ordering::Acquire) != wait.seq {
                    break true;
                }
            }
            _ => break false,
        }
    };
    let status = if abandoned {
        started.kill_and_reap()
    } else {
        Some(started.reap()?)
    };
    #[cfg(test)]
    if let (Some(ends), Some(status)) = (&wait.ends, status) {
        let _ = ends.send(ChildEvent::Ended {
            pid,
            signal: status.signal(),
            code: status.code(),
        });
    }
    #[cfg(not(test))]
    let _ = pid;
    if abandoned {
        return Err(Abandoned.into());
    }
    Ok(ChildRun {
        status: status.context("the preparation's end was not seen")?,
        answer,
        stderr,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Served {
    pub(crate) spirv_writes: u32,
    /// The process's `VmSize` just before the work thread started and its
    /// `VmPeak` after the work, in KiB.
    pub(crate) vm_size_before: Option<u64>,
    pub(crate) vm_peak_after: Option<u64>,
}

/// The child's side: reads the request from standard input, prepares it on
/// one thread of [`THEME_PREPARATION_STACK_BYTES`] and writes the answer to
/// descriptor `answer_fd`.
pub fn serve(answer_fd: RawFd) -> Result<()> {
    ensure!(answer_fd >= 3, "the answer descriptor must be 3 or above");
    // SAFETY: the daemon handed this descriptor to this process alone, by
    // its number, which nothing else here opened.
    let mut answer = unsafe { File::from_raw_fd(answer_fd) };
    serve_into(&mut answer).map(drop)
}

pub(crate) fn serve_into(answer: &mut File) -> Result<Served> {
    let (work, vm_size_before, vm_peak_after) = prepare_from_stdin()?;
    answer
        .write_all(&encode_answer(&work.answer)?)
        .context("the answer cannot be written")?;
    Ok(Served {
        spirv_writes: work.spirv_writes,
        vm_size_before,
        vm_peak_after,
    })
}

fn prepare_from_stdin() -> Result<(ContentWork, Option<u64>, Option<u64>)> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .read_to_end(&mut bytes)
        .context("the request cannot be read")?;
    let request = decode_request(&bytes)?;
    drop(bytes);
    let vm_size_before = vm_kib("VmSize:");
    let worker = std::thread::Builder::new()
        .name("theme-prepare-work".to_owned())
        .stack_size(THEME_PREPARATION_STACK_BYTES)
        .spawn(move || prepare_in_child(&request))
        .context("the preparation thread cannot start")?;
    // A panic aborts in the daemon's build; in a test, it aborts here, so
    // the child ends without an answer either way.
    let work = worker.join().unwrap_or_else(|_| std::process::abort());
    Ok((work, vm_size_before, vm_kib("VmPeak:")))
}

/// A `/proc/self/status` line's value in KiB, for a test child's report;
/// nothing in the daemon's build reads it.
fn vm_kib(field: &str) -> Option<u64> {
    if cfg!(not(test)) {
        return None;
    }
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
pub(crate) mod tests;

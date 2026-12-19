//! Retain development-component stderr without exposing the host journal.
//! Only trusted component processes install this sink, before their workers.

use anyhow::{ensure, Context, Result};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::Instant,
};

pub const DIRECTORY: &str = "component-logs";
const SEGMENT_BYTES: u64 = 16 * 1024 * 1024;

/// Each segment has an immutable writer contract, bound to its inode. The
/// evidence owner can archive a rotated segment or recover an interrupted
/// writer only after acquiring its kernel lease. Legacy logs have no contract.
struct Segment {
    file: File,
    _lease: seeddesk_core::lock_diagnostics::HeldFlock,
    bytes: u64,
    stream: String,
    sequence: u64,
    leaf: String,
}

impl Segment {
    fn create(root: &Path, component: &str) -> Result<Self> {
        Self::create_segment(
            root,
            component,
            uuid::Uuid::new_v4().simple().to_string(),
            0,
            None,
        )
    }

    fn create_segment(
        root: &Path,
        component: &str,
        stream: String,
        sequence: u64,
        previous: Option<&str>,
    ) -> Result<Self> {
        use seeddesk_core::lock_diagnostics::{
            CrossProcessLockPurpose, HeldFlock, LockAcquisitionContext, LockMode, LockProvenance,
        };
        let leaf = format!("{component}-{}.log", uuid::Uuid::new_v4().simple());
        #[allow(clippy::disallowed_methods)]
        // host-open: O_CREAT | O_EXCL makes a new file and never opens one put there, so it cannot wait
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(root.join(&leaf))?;
        let lease = HeldFlock::acquire(
            file.try_clone()?,
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::DiagnosticEvidenceWriter,
        )?
        .map_err(|_| std::io::Error::other("component log lease unavailable"))?;
        let info = file.metadata()?;
        let acquisition = LockAcquisitionContext::capture(
            CrossProcessLockPurpose::DiagnosticEvidenceWriter,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )?;
        let contract = serde_json::json!({"schema":1, "contract":"component_segment_v1",
            "source":leaf, "inode":[info.dev(), info.ino()], "component":component,
            "stream":stream, "sequence":sequence, "previous":previous, "acquisition":acquisition});
        let marker = root.join(format!("{leaf}.writer.json"));
        seeddesk_atomic_file::write(&marker, serde_json::to_vec(&contract)?)?;
        #[allow(clippy::disallowed_methods)]
        // host-open: the component log folder, which only trusted component processes write and no sandbox binds
        File::open(&marker)?.sync_all()?;
        #[allow(clippy::disallowed_methods)]
        // host-open: the component log folder, which only trusted component processes write and no sandbox binds
        File::open(root)?.sync_all()?;
        Ok(Self {
            file,
            _lease: lease,
            bytes: 0,
            stream,
            sequence,
            leaf,
        })
    }

    fn append(&mut self, root: &Path, component: &str, bytes: &[u8]) -> Result<()> {
        if self.bytes >= SEGMENT_BYTES && self.file.sync_all().is_ok() {
            // Prepare before releasing the old lease. On failure keep writing
            // the old segment; availability and evidence outrank rotation.
            if let Ok(next) = Self::create_segment(
                root,
                component,
                self.stream.clone(),
                self.sequence + 1,
                Some(&self.leaf),
            ) {
                *self = next;
            }
        }
        self.file.write_all(bytes)?;
        self.bytes = self.bytes.saturating_add(bytes.len() as u64);
        Ok(())
    }
}

#[derive(Default)]
struct Progress {
    received: u64,
    logged: u64,
    stopped: bool,
    failed: bool,
}

struct Capture {
    reader: OwnedFd,
    progress: Mutex<Progress>,
    changed: Condvar,
}

static CAPTURE: OnceLock<Arc<Capture>> = OnceLock::new();

/// Drains buffered stderr within the exit deadline, snapshotting pipe and reader together so
/// in-flight reads reach the log before returning. Writes to the log before forwarding to stderr,
/// which may be blocked.
pub fn flush_stderr(watchdog: seeddesk_core::clock::Watchdog, deadline: Instant) -> bool {
    let Some(capture) = CAPTURE.get() else {
        return true;
    };
    // Never lock std::io::stderr here; a blocked writer may hold it while exit drain must stay
    // bounded.
    let progress = capture
        .progress
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut pending: libc::c_int = 0;
    if unsafe { libc::ioctl(capture.reader.as_raw_fd(), libc::FIONREAD, &mut pending) } < 0 {
        return false;
    }
    let target = progress.received.saturating_add(pending.max(0) as u64);
    let (progress, _) = seeddesk_wait::wait_condvar_until(
        &capture.changed,
        progress,
        &|| {
            let remaining = deadline.saturating_duration_since(watchdog.now());
            (!remaining.is_zero()).then_some(remaining)
        },
        |progress| progress.logged >= target || progress.stopped,
    );
    progress.logged >= target && !progress.failed
}

/// The process keeps its usual stderr and adds a durable repository-scoped
/// copy. Provider protocols on stdout are unaffected. A failed log sink never
/// makes a component unavailable.
pub fn capture_stderr(common_git: &Path, component: &str) -> Result<()> {
    ensure!(
        !component.is_empty()
            && component.len() <= 64
            && component
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "invalid development component name"
    );
    static SETUP: Mutex<()> = Mutex::new(());
    let _setup = SETUP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if CAPTURE.get().is_some() {
        return Ok(());
    }
    let root = common_git.join("seeddesk").join(DIRECTORY);
    let root = crate::worktree_storage::artifacts::ensure_directory(&root)?;
    let mut log = Segment::create(&root, component).context("create component log segment")?;
    let root: PathBuf = root.to_owned();
    let component = component.to_owned();
    let mut pipe = [-1; 2];
    if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error()).context("create component log pipe");
    }
    let reader = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
    let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
    if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error()).context("prepare component log reader");
    }
    let capture = Arc::new(Capture {
        reader,
        progress: Mutex::new(Progress::default()),
        changed: Condvar::new(),
    });
    let original = unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
    if original < 0 {
        return Err(std::io::Error::last_os_error()).context("retain component stderr");
    }
    let mut original = File::from(unsafe { OwnedFd::from_raw_fd(original) });
    let worker_capture = Arc::clone(&capture);
    thread::Builder::new()
        .name("component-log".into())
        .spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                let mut descriptor = libc::pollfd {
                    fd: worker_capture.reader.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut descriptor, 1, -1) } < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                let mut progress = worker_capture
                    .progress
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let count = unsafe {
                    libc::read(
                        worker_capture.reader.as_raw_fd(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                    )
                };
                if count <= 0 {
                    if count < 0
                        && matches!(
                            std::io::Error::last_os_error().kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        )
                    {
                        continue;
                    }
                    break;
                }
                progress.received = progress.received.saturating_add(count as u64);
                drop(progress);
                let count = count as usize;
                let bytes = &buffer[..count];
                let failed = log.append(&root, &component, bytes).is_err();
                let mut progress = worker_capture
                    .progress
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                progress.logged = progress.logged.saturating_add(count as u64);
                progress.failed |= failed;
                worker_capture.changed.notify_all();
                drop(progress);
                let _ = original.write_all(bytes);
            }
            let mut progress = worker_capture
                .progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            progress.stopped = true;
            worker_capture.changed.notify_all();
        })
        .context("start component log writer")?;
    if unsafe { libc::dup2(writer.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
        return Err(std::io::Error::last_os_error()).context("install component log writer");
    }
    let _ = CAPTURE.set(capture);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_releases_only_completed_segments_and_preserves_all_bytes() {
        let temporary = tempfile::tempdir().unwrap();
        let mut segment = Segment::create(temporary.path(), "test").unwrap();
        segment.append(temporary.path(), "test", b"first").unwrap();
        segment.bytes = SEGMENT_BYTES;
        segment.append(temporary.path(), "test", b"second").unwrap();
        let mut contents = std::fs::read_dir(temporary.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "log"))
            .map(|path| std::fs::read(path).unwrap())
            .collect::<Vec<_>>();
        contents.sort();
        assert_eq!(contents, [b"first".to_vec(), b"second".to_vec()]);
    }

    #[test]
    fn stderr_capture_drains_final_bytes_without_changing_stdout() {
        const CHILD: &str = "SEEDDESK_COMPONENT_LOG_TEST_ROOT";
        const MESSAGE: &[u8] = b"component final failure evidence\n";
        if let Some(root) = std::env::var_os(CHILD) {
            capture_stderr(Path::new(&root), "test-component").unwrap();
            std::io::stdout()
                .write_all(b"stdout protocol frame\n")
                .unwrap();
            std::io::stderr().write_all(MESSAGE).unwrap();
            let watchdog = seeddesk_core::clock::Watchdog::named("component_log.test_drain");
            assert!(flush_stderr(
                watchdog,
                watchdog.deadline(std::time::Duration::from_secs(30))
            ));
            return;
        }
        let temporary = tempfile::tempdir().unwrap();
        std::fs::create_dir(temporary.path().join("seeddesk")).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "component_logs::tests::stderr_capture_drains_final_bytes_without_changing_stdout",
                "--nocapture",
            ])
            .env(CHILD, temporary.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("stdout protocol frame"));
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("component final failure evidence")
        );
        let logs = std::fs::read_dir(temporary.path().join("seeddesk").join(DIRECTORY))
            .unwrap()
            .filter(|entry| {
                entry.as_ref().is_ok_and(|entry| {
                    entry
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "log")
                })
            })
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(std::fs::read(logs[0].path()).unwrap(), MESSAGE);
    }
}

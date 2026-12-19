//! Bounded provenance for managed sessions and executable copies. The account
//! holder publishes and reads it in its runtime.
//!
//! This records identities, never journal contents or launch arguments. Readers
//! decide which programs and events to expose. A failed publication grants no
//! coverage and must not change whether a session or application can launch.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        OnceLock,
    },
    time::Duration,
};

const FILE: &str = "ledger-v1.json";
pub const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1_000;
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SESSIONS: usize = 512;
pub const MAX_EXECUTABLES: usize = 512;
pub const MAX_TOTAL_EXECUTABLES: usize = 8_192;
const MAX_PATH_BYTES: usize = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Moment {
    pub unix_ms: u64,
    pub monotonic_us: u64,
}

impl Moment {
    pub fn now() -> Self {
        Self {
            unix_ms: crate::clock::wall_unix_millis(),
            monotonic_us: crate::clock::measurement_monotonic()
                .as_micros()
                .try_into()
                .unwrap_or(u64::MAX),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executable {
    pub path: String,
    pub device: u64,
    pub inode: u64,
    pub observed: Moment,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// Absent on root-service records. Account records describe only their UID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_uid: Option<u32>,
    pub boot_id: String,
    pub invocation_id: String,
    pub broker_pid: u32,
    pub broker_start_ticks: u64,
    pub started: Moment,
    /// The last instant actually observed by a live broker, or the root exit
    /// hook. An open historical record does not prove the interval after this.
    pub observed: Moment,
    pub ended: bool,
    pub executables_complete: bool,
    pub executables: Vec<Executable>,
    /// Absent on older records: no Mutator coverage can be granted for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Login>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub uid: u32,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
}

fn valid_login_unit(unit: &str) -> bool {
    unit.strip_prefix("session-")
        .and_then(|s| s.strip_suffix(".scope"))
        .is_some_and(|id| {
            !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

pub fn is_mutator_copy(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == "seeddesk-mutator")
}

impl Session {
    fn apply_observation(&mut self, observation: Observation) {
        match observation {
            Observation::Executable(exe) => self.observe_executable(exe),
            Observation::Login(login) => self.login = Some(login),
        }
    }
    fn observe_executable(&mut self, executable: Executable) {
        if !is_mutator_copy(Path::new(&executable.path)) {
            return;
        }
        if let Some(previous) = self.executables.iter().find(|e| e.path == executable.path) {
            // A protected copy never changes in place. Do not give a reused
            // path the old copy's provenance if that invariant was lost.
            if (previous.device, previous.inode) != (executable.device, executable.inode) {
                self.executables_complete = false;
                self.executables.retain(|e| e.path != executable.path);
            }
            return;
        }
        if self.executables.len() == MAX_EXECUTABLES {
            self.executables.remove(0);
            self.executables_complete = false;
        }
        self.executables.push(executable);
    }

    /// Wall time may step backwards; only monotonic time orders this lifetime.
    /// These observed endpoints bound the query without rejecting valid records.
    pub fn wall_bounds(&self) -> (u64, u64) {
        self.executables
            .iter()
            .map(|e| e.observed.unix_ms)
            .chain([self.started.unix_ms, self.observed.unix_ms])
            .fold((u64::MAX, 0), |(start, end), time| {
                (start.min(time), end.max(time))
            })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    schema: u32,
    pub sessions: Vec<Session>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            schema: 1,
            sessions: Vec::new(),
        }
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn valid_executable_path_under(path: &str, applications: &Path) -> bool {
    let path = Path::new(path);
    path.as_os_str().len() <= MAX_PATH_BYTES
        && path.starts_with(applications)
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        && path
            .to_str()
            .is_some_and(|p| !p.contains(['\0', '\n', '\r']))
}

impl Ledger {
    /// Decode against the unresolved managed tree, so tests can check the
    /// format alone. Readers use `decode_for_layout` so managed paths and
    /// account identity agree.
    #[cfg(test)]
    fn decode(bytes: &[u8]) -> Result<Self> {
        Self::decode_under(
            bytes,
            Path::new(crate::locations::ACTIVE_APPLICATIONS_DIRECTORY),
        )
    }

    /// Validate bytes against the selected runtime's managed executable tree
    /// and, for account storage, its exact account identity.
    pub fn decode_for_layout(
        bytes: &[u8],
        layout: &crate::locations::RuntimeLocations,
    ) -> Result<Self> {
        let ledger = Self::decode_under(
            bytes,
            &layout.resolve(crate::locations::ACTIVE_APPLICATIONS_DIRECTORY),
        )?;
        ensure!(
            ledger
                .sessions
                .iter()
                .all(|session| session.account_uid == Some(layout.uid())),
            "foreign account session provenance"
        );
        Ok(ledger)
    }

    fn decode_under(bytes: &[u8], applications: &Path) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_BYTES,
            "session provenance exceeds its byte bound"
        );
        let ledger: Self = serde_json::from_slice(bytes).context("decode session provenance")?;
        ledger.validate_under(applications)?;
        Ok(ledger)
    }

    #[cfg(test)]
    fn validate(&self) -> Result<()> {
        self.validate_under(Path::new(crate::locations::ACTIVE_APPLICATIONS_DIRECTORY))
    }

    fn validate_under(&self, applications: &Path) -> Result<()> {
        ensure!(
            self.schema == 1 && self.sessions.len() <= MAX_SESSIONS,
            "unsupported or excessive session provenance"
        );
        let mut invocations = std::collections::BTreeSet::new();
        let mut total = 0usize;
        for session in &self.sessions {
            ensure!(
                valid_id(&session.boot_id)
                    && valid_id(&session.invocation_id)
                    && invocations.insert(&session.invocation_id)
                    && session.broker_pid > 1
                    && session.broker_start_ticks > 0
                    && session.started.unix_ms > 0
                    && session.started.monotonic_us > 0
                    && session.observed.unix_ms > 0
                    && session.observed.monotonic_us >= session.started.monotonic_us,
                "inconsistent session provenance"
            );
            if let Some(login) = &session.login {
                ensure!(
                    session
                        .account_uid
                        .is_none_or(|uid| uid > 0 && uid == login.uid),
                    "inconsistent account provenance"
                );
                ensure!(
                    login.uid > 0
                        && valid_login_unit(&login.unit)
                        && login.invocation_id.as_deref().is_none_or(valid_id),
                    "inconsistent login provenance"
                );
            }
            ensure!(
                session.executables.len() <= MAX_EXECUTABLES,
                "excessive executable provenance"
            );
            let mut paths = std::collections::BTreeSet::new();
            for exe in &session.executables {
                ensure!(
                    valid_executable_path_under(&exe.path, applications)
                        && exe.inode != 0
                        && paths.insert(&exe.path)
                        && exe.observed.monotonic_us >= session.started.monotonic_us
                        && exe.observed.monotonic_us <= session.observed.monotonic_us
                        && exe.observed.unix_ms > 0,
                    "inconsistent executable provenance"
                );
            }
            total += session.executables.len();
        }
        ensure!(
            total <= MAX_TOTAL_EXECUTABLES,
            "excessive aggregate executable provenance"
        );
        // Two overlapping lifetimes of one PID in a boot cannot both be true.
        for (index, left) in self.sessions.iter().enumerate() {
            for right in &self.sessions[index + 1..] {
                ensure!(
                    left.boot_id != right.boot_id
                        || left.broker_pid != right.broker_pid
                        || left.observed.monotonic_us < right.started.monotonic_us
                        || right.observed.monotonic_us < left.started.monotonic_us,
                    "overlapping broker provenance"
                );
            }
        }
        Ok(())
    }

    pub fn retain(&mut self, now_unix_ms: u64) {
        let oldest = now_unix_ms.saturating_sub(RETENTION_MS);
        self.sessions.retain(|s| s.observed.unix_ms >= oldest);
        self.sessions.sort_by_key(|s| s.observed.unix_ms);
        while self.sessions.len() > MAX_SESSIONS
            || self
                .sessions
                .iter()
                .map(|s| s.executables.len())
                .sum::<usize>()
                > MAX_TOTAL_EXECUTABLES
        {
            self.sessions.remove(0);
        }
        while serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() > MAX_BYTES) {
            self.sessions.remove(0);
        }
    }
}

#[cfg(test)]
fn read_at(directory: &Path, owner: impl Fn(u32) -> bool) -> Result<Ledger> {
    read_at_using(directory, owner, Ledger::decode)
}

fn read_at_using(
    directory: &Path,
    owner: impl Fn(u32) -> bool,
    decode: impl FnOnce(&[u8]) -> Result<Ledger>,
) -> Result<Ledger> {
    let directory_metadata = fs::symlink_metadata(directory)?;
    ensure!(
        directory_metadata.is_dir()
            && !directory_metadata.file_type().is_symlink()
            && owner(directory_metadata.uid())
            && directory_metadata.mode() & 0o022 == 0,
        "session provenance directory is not protected"
    );
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(directory.join(FILE))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && owner(metadata.uid())
            && metadata.mode() & 0o022 == 0
            && metadata.len() <= MAX_BYTES as u64,
        "session provenance file is not protected or bounded"
    );
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    decode(&bytes)
}

fn account_directory(layout: &crate::locations::RuntimeLocations) -> PathBuf {
    layout.private_root().join("session-provenance")
}
pub fn read_for_layout(layout: &crate::locations::RuntimeLocations) -> Result<Ledger> {
    let uid = layout.uid();
    let directory = account_directory(layout);
    crate::runtime_trust::verify_entry(
        layout,
        &directory,
        crate::runtime_trust::RuntimeEntry::Directory,
    )?;
    crate::runtime_trust::verify_entry(
        layout,
        &directory.join(FILE),
        crate::runtime_trust::RuntimeEntry::RegularFile,
    )?;
    read_at_using(
        &directory,
        |owner| owner == uid,
        |bytes| Ledger::decode_for_layout(bytes, layout),
    )
}
fn publish_for_layout(
    layout: &crate::locations::RuntimeLocations,
    ledger: &mut Ledger,
    now_unix_ms: u64,
) -> Result<()> {
    let uid = layout.uid();
    ensure!(
        uid == unsafe { libc::geteuid() },
        "provenance requires the runtime account"
    );
    crate::runtime_installation::prepare_storage(layout)?;
    let directory = account_directory(layout);
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    crate::runtime_trust::verify_entry(
        layout,
        &directory,
        crate::runtime_trust::RuntimeEntry::Directory,
    )?;
    let path = directory.join(FILE);
    if path.try_exists()? {
        crate::runtime_trust::verify_entry(
            layout,
            &path,
            crate::runtime_trust::RuntimeEntry::RegularFile,
        )?;
    }
    ledger.retain(now_unix_ms);
    ledger.validate_under(&layout.resolve(crate::locations::ACTIVE_APPLICATIONS_DIRECTORY))?;
    ensure!(
        ledger
            .sessions
            .iter()
            .all(|session| session.account_uid == Some(uid)),
        "foreign account session provenance"
    );
    let bytes = serde_json::to_vec(ledger)?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "session provenance exceeds its byte bound"
    );
    crate::runtime_installation::write_private_file(path, &bytes)?;
    Ok(())
}

/// The holder calls only after its retained broker pidfd reports exit.
pub fn finish_account(
    layout: &crate::locations::RuntimeLocations,
    invocation: &str,
    pid: u32,
    pidfd: std::os::fd::BorrowedFd<'_>,
) -> Result<()> {
    use std::os::fd::AsRawFd;
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "account exit hook requires its runtime account"
    );
    let mut watch = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    ensure!(
        unsafe { libc::poll(&raw mut watch, 1, 0) } > 0 && watch.revents & libc::POLLIN != 0,
        "broker pidfd has not exited"
    );
    let mut ledger = read_for_layout(layout)?;
    let now = Moment::now();
    if finish_supervised_invocation(&mut ledger, invocation, pid, now) {
        publish_for_layout(layout, &mut ledger, now.unix_ms)?;
    }
    Ok(())
}
fn finish_supervised_invocation(
    ledger: &mut Ledger,
    invocation: &str,
    pid: u32,
    now: Moment,
) -> bool {
    let Some(session) = ledger.sessions.iter_mut().find(|session| {
        session.invocation_id == invocation && session.broker_pid == pid && !session.ended
    }) else {
        return false;
    };
    session.observed = now;
    session.ended = true;
    true
}

pub fn boot_id() -> Result<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .replace('-', "");
    ensure!(valid_id(&id), "invalid kernel boot identity");
    Ok(id)
}

enum Observation {
    Executable(Executable),
    Login(Login),
}
static RECORDING: OnceLock<Option<SyncSender<Observation>>> = OnceLock::new();
static LOST_EXECUTABLE: AtomicBool = AtomicBool::new(false);

/// Called once by the account broker before startup work. The writer publishes
/// only in that account's verified runtime, off the compositor thread, and has
/// no endpoint a generation, app or agent can call.
pub fn start() {
    RECORDING.get_or_init(|| match start_writer() {
        Ok(sender) => Some(sender),
        Err(_) => { eprintln!("SeedDesk warning: session provenance could not be recorded; safe diagnostics have no coverage for this session."); None }
    });
}

fn writer_layout(
    uid: u32,
    resolve: impl FnOnce() -> Result<crate::locations::RuntimeLocations>,
) -> Result<crate::locations::RuntimeLocations> {
    ensure!(
        uid != 0,
        "session provenance requires a non-root runtime account"
    );
    let layout = resolve()?;
    ensure!(
        layout.uid() == uid,
        "session provenance requires its runtime account"
    );
    Ok(layout)
}

fn start_writer() -> Result<SyncSender<Observation>> {
    let layout = writer_layout(
        unsafe { libc::geteuid() },
        crate::locations::RuntimeLocations::from_session,
    )?;
    let invocation_id = std::env::var("INVOCATION_ID")?;
    ensure!(
        valid_id(&invocation_id),
        "invalid managed session invocation"
    );
    let pid = std::process::id();
    let process = crate::process_facts::reference(&PathBuf::from(format!("/proc/{pid}")), pid)?
        .context("broker process identity unavailable")?;
    let started = Moment::now();
    let session = Session {
        account_uid: Some(layout.uid()),
        boot_id: boot_id()?,
        invocation_id,
        broker_pid: pid,
        broker_start_ticks: process.start_ticks,
        started,
        observed: started,
        ended: false,
        executables_complete: true,
        executables: Vec::new(),
        login: None,
    };
    let (sender, receiver) = mpsc::sync_channel::<Observation>(512);
    std::thread::Builder::new().name("session-provenance".into()).spawn(move || {
        // An absent/corrupt history grants nothing. A new trusted session may
        // replace it, without inventing identities for the missing history.
        let mut ledger = read_for_layout(&layout).unwrap_or_default();
        let mut session = session;
        let mut failed = false;
        loop {
            ledger.sessions.retain(|s| s.invocation_id != session.invocation_id);
            session.observed = Moment::now();
            session.executables_complete &= !LOST_EXECUTABLE.load(Ordering::Relaxed);
            ledger.sessions.push(session.clone());
            if publish_for_layout(&layout, &mut ledger, session.observed.unix_ms).is_err() {
                if !failed { eprintln!("SeedDesk warning: session provenance could not be published; safe diagnostics may not cover this session."); }
                failed = true;
            } else { failed = false; }
            let first = match receiver.recv_timeout(Duration::from_secs(60)) {
                Ok(record) => Some(record),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            // A registry can register dozens of copies at once. Drain one
            // bounded batch before publishing, rather than rewriting a long
            // history separately for every copy.
            for observation in first.into_iter().chain(receiver.try_iter().take(511)) {
                session.apply_observation(observation);
            }
        }
    })?;
    Ok(sender)
}

fn executable_identity(path: &Path, observed: Moment) -> Result<Executable> {
    let layout = crate::locations::RuntimeLocations::from_session()?;
    executable_identity_for_layout(&layout, path, observed)
}
fn executable_identity_for_layout(
    layout: &crate::locations::RuntimeLocations,
    path: &Path,
    observed: Moment,
) -> Result<Executable> {
    let path_text = path.to_str().context("non-UTF-8 managed executable")?;
    ensure!(
        valid_executable_path_under(
            path_text,
            &layout.resolve(crate::locations::ACTIVE_APPLICATIONS_DIRECTORY)
        ),
        "executable is outside the managed copy directory"
    );
    let metadata = {
        let uid = layout.uid();
        crate::runtime_trust::verify_entry(
            layout,
            path.parent().context("managed executable has no parent")?,
            crate::runtime_trust::RuntimeEntry::Directory,
        )?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file() && metadata.uid() == uid && metadata.mode() & 0o111 != 0 && metadata.mode() & 0o022 == 0, "managed executable must be a regular executable owned by the account without group or other writers");
        metadata
    };
    Ok(Executable {
        path: path_text.into(),
        device: metadata.dev(),
        inode: metadata.ino(),
        observed,
    })
}

/// Register a Mutator copy while registry preparation still owns the verified
/// path. Queue its identity, so discarding a prepared registry cannot race a
/// later path lookup or make coverage incomplete. Other apps consume no slots.
pub fn observe_executable(path: &Path) {
    if !is_mutator_copy(path) {
        return;
    }
    if let Some(Some(sender)) = RECORDING.get() {
        match executable_identity(path, Moment::now()) {
            Ok(exe) => {
                if sender.try_send(Observation::Executable(exe)).is_err() {
                    LOST_EXECUTABLE.store(true, Ordering::Relaxed);
                }
            }
            Err(_) => LOST_EXECUTABLE.store(true, Ordering::Relaxed),
        }
    }
}

/// Called during startup after the broker has verified and adopted this exact
/// login. Read systemd's cgroup invocation marker when the host provides one;
/// never confuse the login scope's invocation with the broker service's.
pub fn observe_login(uid: u32, cgroup_procs: &Path) {
    let Some(directory) = cgroup_procs.parent() else {
        return;
    };
    let Some(unit) = directory
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| valid_login_unit(s))
    else {
        return;
    };
    let login = Login {
        uid,
        unit: unit.to_owned(),
        invocation_id: login_invocation(directory),
    };
    if let Some(Some(sender)) = RECORDING.get() {
        // Missing login metadata grants no Mutator coverage.
        let _ = sender.try_send(Observation::Login(login));
    }
}

fn login_invocation(directory: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let directory = std::ffi::CString::new(directory.as_os_str().as_bytes()).ok()?;
    let mut buffer = [0u8; 32];
    for attribute in [c"trusted.invocation_id", c"user.invocation_id"] {
        // SAFETY: path and attribute are terminated strings; the buffer holds
        // exactly the supplied capacity. systemd writes 32 ASCII hex bytes.
        let length = unsafe {
            libc::getxattr(
                directory.as_ptr(),
                attribute.as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if length == 32 {
            let id = std::str::from_utf8(&buffer).ok()?;
            if valid_id(id) {
                return Some(id.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "session_provenance_tests.rs"]
mod tests;

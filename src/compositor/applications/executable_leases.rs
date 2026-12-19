//! Exact executable custody, independent of a launching client's descendants.
use super::*;
use crate::desktop_protocol::{
    validate_executable_expiry, validate_executable_lease_ref, validate_prepared_executables,
    ExecutableLeaseRef, ExecutableRequestId, ExecutableSourceIdentity, PreparedExecutable,
    PreparedExecutableState, MAX_EXECUTABLE_LEASE_ERROR_BYTES, MAX_EXECUTABLE_LEASE_PATH_BYTES,
    MAX_PREPARED_EXECUTABLES,
};

/// Executable custody expires on behaviour time, in microseconds of
/// `CLOCK_MONOTONIC` so the generation reads the same clock.
fn executable_now() -> Result<u64> {
    u64::try_from(crate::clock::behaviour_monotonic().as_micros())
        .context("executable custody clock overflow")
}

#[derive(Clone, Copy)]
enum PreparationClock {
    Monotonic,
    #[cfg(test)]
    Fixed(u64),
    #[cfg(test)]
    Steps {
        times: [u64; 4],
        next: usize,
    },
}

impl PreparationClock {
    fn now(&mut self) -> Result<u64> {
        match self {
            Self::Monotonic => executable_now(),
            #[cfg(test)]
            Self::Fixed(now) => Ok(*now),
            #[cfg(test)]
            Self::Steps { times, next } => {
                let now = times[*next];
                *next += 1;
                Ok(now)
            }
        }
    }
}

fn executable_reason(error: &anyhow::Error) -> String {
    let mut result = String::new();
    for ch in format!("{error:#}").chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if result.len() + ch.len_utf8() > MAX_EXECUTABLE_LEASE_ERROR_BYTES {
            break;
        }
        result.push(ch);
    }
    if result.is_empty() {
        "Executable custody could not finish.".to_owned()
    } else {
        result
    }
}

fn lease_open(parent: &File, name: &str, flags: i32) -> Result<File> {
    let name = CString::new(name)?;
    // SAFETY: parent is retained and name is a terminated component, never a caller path.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("open retained executable entry");
    }
    // SAFETY: openat returned one newly owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn lease_unlink(parent: &File, name: &str, directory: bool) -> Result<()> {
    let name = CString::new(name)?;
    // SAFETY: parent is retained and name is a terminated component.
    let result = unsafe {
        libc::unlinkat(
            parent.as_raw_fd(),
            name.as_ptr(),
            if directory { libc::AT_REMOVEDIR } else { 0 },
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("retire retained executable entry");
    }
    Ok(())
}

fn lease_identity(file: &File) -> Result<(u64, u64)> {
    let value = file.metadata()?;
    Ok((value.dev(), value.ino()))
}

struct ExecutableFile {
    parent: Arc<File>,
    name: String,
    directory: Option<File>,
    identity: Option<(u64, u64)>,
    executable: Option<(u64, u64)>,
}

impl ExecutableFile {
    fn retire(&mut self) -> Result<()> {
        let named = lease_open(
            &self.parent,
            &self.name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )?;
        ensure!(
            Some(lease_identity(&named)?) == self.identity,
            "executable allocation directory changed or has unconfirmed ownership"
        );
        if let Some(identity) = self.executable {
            let directory = self
                .directory
                .as_ref()
                .context("executable directory handle unavailable")?;
            match lease_open(directory, "executable", libc::O_PATH | libc::O_NOFOLLOW) {
                Ok(file) => {
                    ensure!(
                        file.metadata()?.is_file() && lease_identity(&file)? == identity,
                        "executable allocation file changed"
                    );
                    lease_unlink(directory, "executable", false)?;
                }
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|source| source.kind() == std::io::ErrorKind::NotFound) => {}
                Err(error) => return Err(error),
            }
            self.executable = None;
        }
        // A partial earlier cleanup may have removed the link, but never a
        // replacement directory or an unowned child left in this directory.
        lease_unlink(&self.parent, &self.name, true)
    }
}

struct ExecutableAllocation {
    record: PreparedExecutable,
    file: Option<ExecutableFile>,
    after_retirement: Option<PreparedExecutableState>,
    retry_cleanup_at: u64,
}

impl ExecutableAllocation {
    /// Revoke permission logically without unlinking, preserving the image inode stamp until
    /// Runtime's image transaction.
    fn revoke(&mut self, result: PreparedExecutableState, now: u64) {
        if self.record.result.is_terminal() || self.after_retirement.is_some() {
            return;
        }
        self.after_retirement = Some(result);
        self.record.result = PreparedExecutableState::Retiring {
            reason: "Executable cleanup is pending.".to_owned(),
        };
        self.retry_cleanup_at = now;
    }

    fn retire(&mut self, result: PreparedExecutableState, now: u64) -> Result<()> {
        self.after_retirement = Some(result);
        if let Some(file) = &mut self.file {
            if let Err(error) = file.retire() {
                self.record.result = PreparedExecutableState::Retiring {
                    reason: executable_reason(&error),
                };
                self.retry_cleanup_at = now.saturating_add(1_000_000);
                return Err(error);
            }
        }
        self.file = None;
        self.record.result = self
            .after_retirement
            .take()
            .expect("retained retirement result");
        Ok(())
    }
}

struct ExecutablePool {
    session: String,
    directory: PathBuf,
    parent: Arc<File>,
    next: u64,
    allocations: Vec<ExecutableAllocation>,
    /// Single-slot reservation; stays occupied after cleanup failure until that exact file retires.
    tentative: Option<ExecutableAllocation>,
}

impl ExecutablePool {
    fn snapshot(&self) -> Vec<PreparedExecutable> {
        self.allocations
            .iter()
            .map(|item| item.record.clone())
            .collect()
    }

    fn require_delivery(&self, delivered: &[PreparedExecutable]) -> Result<()> {
        for record in delivered {
            ensure!(
                record.result.is_terminal()
                    && self
                        .allocations
                        .iter()
                        .any(|item| { item.record == *record && item.file.is_none() }),
                "executable result no longer belongs to the delivered broker snapshot"
            );
        }
        Ok(())
    }

    fn stage(
        &mut self,
        request: ExecutableRequestId,
        application: &ActiveApplication,
        expires: u64,
        delivered: &[PreparedExecutable],
        mut clock: PreparationClock,
    ) -> Result<ExecutableLeaseRef> {
        self.require_delivery(delivered)?;
        let now = clock.now()?;
        validate_executable_expiry(expires, now)?;
        ensure!(
            self.tentative.is_none(),
            "executable preparation custody is already occupied"
        );
        ensure!(
            !self
                .allocations
                .iter()
                .any(|item| item.record.request == request),
            "executable preparation request is already retained"
        );
        ensure!(
            self.allocations.len() < MAX_PREPARED_EXECUTABLES || !delivered.is_empty(),
            "executable result custody is full"
        );
        ensure!(
            matches!(&application.spec.source, ApplicationSource::Bundled { .. }),
            "only a declared bundled executable can be prepared"
        );
        let build_id = application
            .build_id
            .as_ref()
            .context("bundled executable has no probed build")?;
        validate_build_identity(build_id)?;
        let source = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&application.executable)
            .context("open exact bundled executable")?;
        let metadata = source.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.dev() > 0
                && metadata.ino() > 0
                && metadata.permissions().mode() & 0o111 != 0,
            "bundled executable has no retained executable inode"
        );
        let serial = self.next;
        let next = serial
            .checked_add(1)
            .filter(|_| serial != 0)
            .context("executable allocation serial exhausted")?;
        let reference = ExecutableLeaseRef {
            session: self.session.clone(),
            serial,
        };
        let name = serial.to_string();
        let directory = self.directory.join(&name);
        let path = directory.join("executable");
        let text = path
            .to_str()
            .context("executable allocation path is not UTF-8")?
            .to_owned();
        ensure!(
            text.len() <= MAX_EXECUTABLE_LEASE_PATH_BYTES,
            "executable allocation path exceeds its bound"
        );
        let record = PreparedExecutable {
            request,
            reference: reference.clone(),
            application_id: application.spec.id.clone(),
            source: ExecutableSourceIdentity {
                build_id: build_id.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            expires_monotonic_micros: expires,
            result: PreparedExecutableState::Prepared { path: text },
        };
        validate_prepared_executables(std::slice::from_ref(&record))?;
        // Count and worst-case encoded bytes are reserved before mkdir/link.
        // The serial advances even when preparation or adoption is refused.
        self.next = next;
        self.tentative = Some(ExecutableAllocation {
            record,
            file: None,
            after_retirement: None,
            retry_cleanup_at: 0,
        });
        let prepared = (|| -> Result<()> {
            validate_executable_expiry(expires, clock.now()?)?;
            fs::DirBuilder::new().mode(0o711).create(&directory)?;
            // Register custody right after mkdir so an open/stat failure still retires the
            // directory rather than leaking it.
            self.tentative.as_mut().expect("reserved allocation").file = Some(ExecutableFile {
                parent: self.parent.clone(),
                name: name.clone(),
                directory: None,
                identity: None,
                executable: None,
            });
            let owned = lease_open(
                &self.parent,
                &name,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
            )?;
            let identity = lease_identity(&owned)?;
            let held = self
                .tentative
                .as_mut()
                .expect("reserved allocation")
                .file
                .as_mut()
                .expect("created directory");
            held.identity = Some(identity);
            held.directory = Some(owned);
            held.directory
                .as_ref()
                .expect("retained directory")
                .set_permissions(fs::Permissions::from_mode(0o711))?;
            validate_executable_expiry(expires, clock.now()?)?;
            // descriptor-path: in-process linkat of the broker's own held source
            let opened = CString::new(format!("/proc/self/fd/{}", source.as_raw_fd()))?;
            let target = CString::new("executable")?;
            let parent = held.directory.as_ref().expect("retained directory");
            // Record the target (dev, ino) before linkat so cleanup verifies that exact inode on
            // failure.
            held.executable = Some((metadata.dev(), metadata.ino()));
            // SAFETY: source remains open; proc resolves that exact descriptor,
            // and target is one component under the retained allocation FD.
            if unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    opened.as_ptr(),
                    parent.as_raw_fd(),
                    target.as_ptr(),
                    libc::AT_SYMLINK_FOLLOW,
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error())
                    .context("retain bundled executable inode");
            }
            let linked = lease_open(
                held.directory.as_ref().expect("retained directory"),
                "executable",
                libc::O_PATH | libc::O_NOFOLLOW,
            )?;
            let identity = lease_identity(&linked)?;
            ensure!(
                linked.metadata()?.is_file() && identity == (metadata.dev(), metadata.ino()),
                "bundled executable changed while its hard link was prepared"
            );
            // If preparation used the remaining lease time, undo this exact
            // partial link under the same image transaction before answering.
            validate_executable_expiry(expires, clock.now()?)?;
            Ok(())
        })();
        if let Err(error) = prepared {
            let failure = PreparedExecutableState::Failed {
                reason: executable_reason(&error),
            };
            if let Err(cleanup) = self
                .tentative
                .as_mut()
                .expect("reserved allocation")
                .retire(failure, now)
            {
                warn!(
                    event = "executable_preparation_cleanup_failed",
                    error = %format_args!("{cleanup:#}")
                );
            }
        }
        Ok(reference)
    }

    fn abandon(&mut self, reference: &ExecutableLeaseRef, now: u64) {
        let Some(item) = &mut self.tentative else {
            return;
        };
        assert_eq!(
            &item.record.reference, reference,
            "only this tentative allocation may retire"
        );
        if item.file.is_none() {
            self.tentative = None;
        } else {
            // Drop may run outside Runtime's image transaction; revoke logically and defer unlink
            // to guarded maintenance.
            item.revoke(PreparedExecutableState::Released, now);
        }
    }

    fn commit(&mut self, delivered: &[PreparedExecutable], staged: Option<&ExecutableLeaseRef>) {
        self.require_delivery(delivered)
            .expect("actual adoption retains exact result custody");
        if let Some(reference) = staged {
            assert_eq!(
                &self
                    .tentative
                    .as_ref()
                    .expect("staged executable custody")
                    .record
                    .reference,
                reference,
                "adoption must own the exact tentative allocation"
            );
        }
        self.allocations
            .retain(|item| !delivered.contains(&item.record));
        if staged.is_some() {
            self.allocations.push(
                self.tentative
                    .take()
                    .expect("committed executable allocation"),
            );
        }
        assert!(self.allocations.len() <= MAX_PREPARED_EXECUTABLES);
    }

    fn allocation(&mut self, reference: &ExecutableLeaseRef) -> Result<&mut ExecutableAllocation> {
        validate_executable_lease_ref(reference)?;
        self.allocations
            .iter_mut()
            .find(|item| item.record.reference == *reference)
            .context("executable allocation is not owned by this broker")
    }

    fn consume(&mut self, reference: &ExecutableLeaseRef, now: u64) -> Result<()> {
        let item = self.allocation(reference)?;
        ensure!(
            matches!(item.record.result, PreparedExecutableState::Prepared { .. }),
            "executable allocation has no unused launch permission"
        );
        if now >= item.record.expires_monotonic_micros {
            item.revoke(PreparedExecutableState::Expired, now);
            bail!("executable allocation expired before launch admission");
        }
        ensure!(
            item.file.is_some(),
            "prepared executable lost its file custody"
        );
        item.record.result = PreparedExecutableState::Dispatched;
        Ok(())
    }

    fn require_dispatched(&mut self, reference: &ExecutableLeaseRef, now: u64) -> Result<()> {
        let item = self.allocation(reference)?;
        ensure!(
            matches!(item.record.result, PreparedExecutableState::Dispatched),
            "required executable has no live consumed launch permission"
        );
        if now >= item.record.expires_monotonic_micros {
            item.revoke(PreparedExecutableState::Expired, now);
            bail!("required executable expired before process dispatch");
        }
        ensure!(
            item.file.is_some(),
            "required executable lost its file custody"
        );
        Ok(())
    }

    fn release(&mut self, reference: &ExecutableLeaseRef, now: u64) -> Result<()> {
        let item = self.allocation(reference)?;
        if item.record.result.is_terminal() {
            return Ok(());
        }
        item.revoke(PreparedExecutableState::Released, now);
        Ok(())
    }

    fn failed(
        &mut self,
        reference: &ExecutableLeaseRef,
        error: &anyhow::Error,
        now: u64,
    ) -> Result<()> {
        let item = self.allocation(reference)?;
        if item.record.result.is_terminal() || item.after_retirement.is_some() {
            // Expiry/release may have retired a deferred launch first. Its
            // original terminal cause survives that launch's later refusal.
            return Ok(());
        }
        ensure!(
            matches!(item.record.result, PreparedExecutableState::Dispatched),
            "launch failure does not own a dispatched executable"
        );
        item.revoke(
            PreparedExecutableState::Failed {
                reason: executable_reason(error),
            },
            now,
        );
        Ok(())
    }

    fn revoke_expired(&mut self, now: u64) {
        for item in &mut self.allocations {
            if now >= item.record.expires_monotonic_micros {
                item.revoke(PreparedExecutableState::Expired, now);
            }
        }
    }

    /// When the next lease expires or a pending cleanup is tried again, in
    /// the same microseconds as [`executable_now`].
    fn next_due(&self) -> Option<u64> {
        let retry = |item: &ExecutableAllocation| {
            item.after_retirement
                .as_ref()
                .map(|_| item.retry_cleanup_at)
        };
        self.allocations
            .iter()
            .filter_map(|item| {
                retry(item).or_else(|| {
                    (!item.record.result.is_terminal())
                        .then_some(item.record.expires_monotonic_micros)
                })
            })
            .chain(self.tentative.as_ref().and_then(retry))
            .min()
    }

    fn cleanup_due(&self, now: u64) -> bool {
        self.allocations
            .iter()
            .chain(self.tentative.iter())
            .any(|item| item.after_retirement.is_some() && now >= item.retry_cleanup_at)
    }

    /// Caller has reserved Runtime's image barrier before any filesystem change.
    fn retire_pending(&mut self, now: u64) {
        for item in &mut self.allocations {
            if let Some(terminal) = item
                .after_retirement
                .clone()
                .filter(|_| now >= item.retry_cleanup_at)
            {
                if let Err(error) = item.retire(terminal, now) {
                    warn!(
                        event = "executable_retirement_failed",
                        error = %format_args!("{error:#}")
                    );
                }
            }
        }
        // An unadopted cleanup failure stays private and consumes the single
        // preparation credit. Only cleanup repeats; no link or launch does.
        if let Some(item) = &mut self.tentative {
            if let Some(terminal) = item
                .after_retirement
                .clone()
                .filter(|_| now >= item.retry_cleanup_at)
            {
                if item.retire(terminal, now).is_ok() {
                    self.tentative = None;
                }
            }
        }
    }
}

impl Drop for ExecutablePool {
    fn drop(&mut self) {
        let now = executable_now().unwrap_or(0);
        for item in self.allocations.iter_mut().chain(self.tentative.iter_mut()) {
            if let Err(error) = item.retire(PreparedExecutableState::Released, now) {
                warn!(
                    event = "executable_session_cleanup_failed",
                    error = %format_args!("{error:#}")
                );
            }
        }
        if let Err(error) = fs::remove_dir(&self.directory) {
            warn!(event = "executable_session_directory_retained", %error);
        }
    }
}

/// Custody exists immediately after successful creation. Before the pool is
/// installed this directory has no allocations, so only empty removal is valid.
struct CreatedExecutableDirectory {
    path: PathBuf,
    identity: Option<(u64, u64)>,
}

impl CreatedExecutableDirectory {
    fn finish(self, initialized: Result<File>) -> Result<File> {
        match initialized {
            Ok(file) => Ok(file),
            Err(original) => {
                let cleanup = (|| -> Result<()> {
                    let expected = self
                        .identity
                        .context("new executable directory identity was not observed")?;
                    let current = fs::symlink_metadata(&self.path)?;
                    ensure!(
                        current.is_dir() && (current.dev(), current.ino()) == expected,
                        "new executable directory was replaced before cleanup"
                    );
                    fs::remove_dir(&self.path)
                        .context("remove empty uninitialized executable directory")
                })();
                match cleanup {
                    Ok(()) => Err(original),
                    Err(cleanup) => Err(original.context(format!(
                        "executable directory initialization cleanup also failed: {cleanup:#}"
                    ))),
                }
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct ExecutableLeasePool {
    inner: Arc<Mutex<ExecutablePool>>,
}

impl ExecutableLeasePool {
    pub(super) fn new(active: &Path) -> Result<Self> {
        let session = Uuid::new_v4().simple().to_string();
        let directory = active.join(format!("executable-leases-{session}"));
        fs::DirBuilder::new().mode(0o711).create(&directory)?;
        let mut created = CreatedExecutableDirectory {
            path: directory.clone(),
            identity: None,
        };
        let initialized = (|| -> Result<File> {
            let metadata = fs::symlink_metadata(&directory)?;
            ensure!(
                metadata.is_dir(),
                "new executable session directory is not a directory"
            );
            created.identity = Some((metadata.dev(), metadata.ino()));
            let parent = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&directory)?;
            ensure!(
                lease_identity(&parent)? == created.identity.expect("observed directory"),
                "new executable session directory changed during initialization"
            );
            parent.set_permissions(fs::Permissions::from_mode(0o711))?;
            Ok(parent)
        })();
        let parent = created.finish(initialized)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(ExecutablePool {
                session,
                directory,
                parent: Arc::new(parent),
                next: 1,
                allocations: Vec::new(),
                tentative: None,
            })),
        })
    }

    pub(super) fn snapshot(&self) -> Vec<PreparedExecutable> {
        self.inner.lock().expect("executable pool").snapshot()
    }

    fn next_due(&self) -> Option<u64> {
        self.inner.lock().expect("executable pool").next_due()
    }

    fn revoke_expired(&self, now: u64) -> bool {
        let mut pool = self.inner.lock().expect("executable pool");
        pool.revoke_expired(now);
        pool.cleanup_due(now)
    }

    fn retire_pending(&self, now: u64) {
        self.inner
            .lock()
            .expect("executable pool")
            .retire_pending(now);
    }

    pub(super) fn consume(&self, reference: &ExecutableLeaseRef) -> Result<()> {
        self.inner
            .lock()
            .expect("executable pool")
            .consume(reference, executable_now()?)
    }

    pub(super) fn require_dispatched(&self, reference: &ExecutableLeaseRef) -> Result<()> {
        self.inner
            .lock()
            .expect("executable pool")
            .require_dispatched(reference, executable_now()?)
    }

    pub(super) fn release(&self, reference: &ExecutableLeaseRef) -> Result<()> {
        self.inner
            .lock()
            .expect("executable pool")
            .release(reference, executable_now()?)
    }

    pub(super) fn failed(
        &self,
        reference: &ExecutableLeaseRef,
        error: &anyhow::Error,
    ) -> Result<()> {
        self.inner
            .lock()
            .expect("executable pool")
            .failed(reference, error, executable_now()?)
    }
}

pub(super) struct PreparedExecutableResponse {
    requested: Option<(ExecutableRequestId, String, u64)>,
    delivered: Vec<PreparedExecutable>,
    staged: Option<ExecutableLeaseRef>,
    pool: Option<Arc<Mutex<ExecutablePool>>>,
    adopted: bool,
}

impl PreparedExecutableResponse {
    pub(super) fn empty() -> Self {
        Self {
            requested: None,
            delivered: Vec::new(),
            staged: None,
            pool: None,
            adopted: false,
        }
    }

    pub(super) fn prepare(action: &DesktopAction, before: &[PreparedExecutable]) -> Result<Self> {
        validate_prepared_executables(before)?;
        let actions = match action {
            DesktopAction::Batch { actions } => actions.as_slice(),
            action => std::slice::from_ref(action),
        };
        ensure!(
            actions.len() <= MAX_DESKTOP_ACTIONS
                && !actions
                    .iter()
                    .any(|action| matches!(action, DesktopAction::Batch { .. })),
            "executable preparation requires a bounded flat action response"
        );
        let mut answer = Self::empty();
        answer.delivered = before
            .iter()
            .filter(|record| record.result.is_terminal())
            .cloned()
            .collect();
        for action in actions {
            let action = if let DesktopAction::WithDesktopIntent {
                operation: action, ..
            } = action
            {
                ensure!(
                    crate::desktop_protocol::accepts_retained_desktop_intent(action),
                    "retained intent requires one launch or directed service event"
                );
                action.as_ref()
            } else {
                action
            };
            match action {
                DesktopAction::PrepareExecutable {
                    request,
                    application_id,
                    expires_monotonic_micros,
                } => {
                    ensure!(
                        answer.requested.is_none(),
                        "a response may prepare only one executable"
                    );
                    answer.requested =
                        Some((*request, application_id.clone(), *expires_monotonic_micros));
                }
                DesktopAction::ReleaseExecutable { reference }
                | DesktopAction::LaunchApplication {
                    required_executable: Some(reference),
                    ..
                } => {
                    validate_executable_lease_ref(reference)?;
                }
                _ => {}
            }
        }
        Ok(answer)
    }

    pub(super) fn reserve(
        &mut self,
        pool: &ExecutableLeasePool,
        registry: &ApplicationRegistry,
    ) -> Result<()> {
        self.reserve_with_clock(pool, registry, PreparationClock::Monotonic)
    }

    #[cfg(test)]
    fn reserve_at(
        &mut self,
        pool: &ExecutableLeasePool,
        registry: &ApplicationRegistry,
        now: u64,
    ) -> Result<()> {
        self.reserve_with_clock(pool, registry, PreparationClock::Fixed(now))
    }

    #[cfg(test)]
    pub(in crate::compositor) fn reserve_at_steps(
        &mut self,
        pool: &ExecutableLeasePool,
        registry: &ApplicationRegistry,
        times: [u64; 4],
    ) -> Result<()> {
        self.reserve_with_clock(pool, registry, PreparationClock::Steps { times, next: 0 })
    }

    fn reserve_with_clock(
        &mut self,
        pool: &ExecutableLeasePool,
        registry: &ApplicationRegistry,
        clock: PreparationClock,
    ) -> Result<()> {
        ensure!(
            self.pool.is_none(),
            "executable response already reserved custody"
        );
        let mut actual = pool.inner.lock().expect("executable pool");
        actual.require_delivery(&self.delivered)?;
        if let Some((request, application, expires)) = &self.requested {
            let source = registry
                .applications
                .get(application)
                .context("undeclared executable source")?;
            self.staged = Some(actual.stage(*request, source, *expires, &self.delivered, clock)?);
        }
        self.pool = Some(pool.inner.clone());
        Ok(())
    }

    pub(super) fn adopted_if_reserved(&mut self, pool: &ExecutableLeasePool) {
        if self.pool.is_some() {
            self.adopted(pool);
        }
    }

    pub(super) fn adopted(&mut self, pool: &ExecutableLeasePool) {
        assert!(!self.adopted, "executable response may adopt only once");
        let custody = self
            .pool
            .as_ref()
            .expect("response reserved executable custody");
        assert!(
            Arc::ptr_eq(custody, &pool.inner),
            "adoption crossed executable pool ownership"
        );
        custody
            .lock()
            .expect("executable pool")
            .commit(&self.delivered, self.staged.as_ref());
        self.adopted = true;
    }

    pub(super) fn is_adopted(&self) -> bool {
        self.adopted
    }

    pub(super) fn owns_preparation(&self, request: ExecutableRequestId) -> bool {
        self.adopted
            && self.staged.is_some()
            && self
                .requested
                .as_ref()
                .is_some_and(|(owned, _, _)| *owned == request)
    }
}

impl Drop for PreparedExecutableResponse {
    fn drop(&mut self) {
        if !self.adopted {
            if let (Some(pool), Some(staged)) = (&self.pool, &self.staged) {
                pool.lock()
                    .expect("executable pool")
                    .abandon(staged, executable_now().unwrap_or(0));
            }
        }
    }
}

impl Runtime {
    pub(super) fn synchronize_executable_snapshot(&mut self) {
        let current = self.executable_leases.snapshot();
        if current != self.wayland.desktop_prepared_executables {
            self.wayland.desktop_prepared_executables = current;
            self.executable_snapshot_changed = true;
        }
    }

    pub(super) fn failed_required_executable(
        &mut self,
        reference: &ExecutableLeaseRef,
        error: &anyhow::Error,
    ) {
        if let Err(cleanup) = self.executable_leases.failed(reference, error) {
            warn!(
                event = "required_executable_failure_retained",
                error = %format_args!("{cleanup:#}")
            );
        }
        self.synchronize_executable_snapshot();
    }

    pub(super) fn executable_lease_deadline(&self) -> Option<Instant> {
        let due = self.executable_leases.next_due()?;
        let now = executable_now().ok()?;
        Some(crate::clock::behaviour() + Duration::from_micros(due.saturating_sub(now)))
    }

    pub(super) fn maintain_executable_leases(&mut self) {
        let now = match executable_now() {
            Ok(now) => now,
            Err(error) => {
                error!(event = "executable_maintenance_unavailable", %error);
                return;
            }
        };
        let cleanup_due = self.executable_leases.revoke_expired(now);
        // Logical expiry/release/failure never waits for a startup's strict
        // snapshot/hash. Busy cleanup changes no stamp and retains every owner.
        if cleanup_due && self.registry_images_ready_for_change() {
            let _ = self.with_registry_image_transaction(|runtime| {
                runtime.executable_leases.retire_pending(now);
            });
        }
        self.retire_invalid_executable_launches();
        self.synchronize_executable_snapshot();
        if self.executable_snapshot_changed
            && self.desktop_restored
            && self.wayland.desktop_error.is_none()
        {
            // This runs at the next loop boundary, after every action in the
            // previous adopted response. It carries no elapsed animation time.
            self.executable_snapshot_changed = false;
            self.dispatch_desktop_event(DesktopEvent::PreparedExecutablesChanged);
        }
    }
}

#[cfg(test)]
#[path = "executable_lease_tests.rs"]
mod tests;

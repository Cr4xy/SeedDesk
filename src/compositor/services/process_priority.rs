use super::*;
use crate::dedicated_cores::{
    CoreMap, CoresAnswer, CoresOutcome, CoresRequest, DedicatedCores, SystemHierarchy, Wanted,
    DEDICATED_CORES_REQUEST_MAGIC,
};
use crate::process_priority::{
    answer, carry_out, pin, read_request_bytes, PriorityOutcome, PriorityRequest,
    PROCESS_PRIORITY_SOCKET_NAME, PROCESS_PRIORITY_SOCKET_PATH,
};
use crate::resource_control::{
    background_work_control_group, BackgroundCpuPartition, CPU_SYSFS_ROOT,
};
use crate::socket_end::end_socket;
use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex, PoisonError};

/// Live handle allowing the broker to activate dedicated-core allocation once
/// background-work resource control becomes available via Retry, while keeping
/// process niceness active the entire time.
pub(super) struct ProcessPriorityHandle {
    dedications: Arc<Mutex<Option<Arc<DedicationService>>>>,
}

impl ProcessPriorityHandle {
    pub(super) fn enable_dedications(&self, cpus: &BackgroundCpuPartition) {
        let mut slot = self
            .dedications
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return;
        }
        *slot = start_dedications(cpus);
    }
}

/// Starts the broker priority/dedicated-core socket for session_uid; the broker supplies niceness
/// capability and cgroup ownership while crate::process_priority and crate::dedicated_cores
/// validate requests.
pub(super) fn insert_process_priority_source(
    session_uid: u32,
    cpus: Option<&BackgroundCpuPartition>,
) -> Result<(PathBuf, ProcessPriorityHandle)> {
    let path = service_runtime_directory()?.join(PROCESS_PRIORITY_SOCKET_NAME);
    ensure!(
        path == crate::locations::RuntimeLocations::from_session()?
            .resolve(PROCESS_PRIORITY_SOCKET_PATH),
        "managed runtime directory produced an unexpected process-priority endpoint {}",
        path.display()
    );
    let handle = insert_process_priority_source_at(&path, session_uid, cpus)?;
    Ok((path, handle))
}

pub(super) fn insert_process_priority_source_at(
    path: &Path,
    session_uid: u32,
    cpus: Option<&BackgroundCpuPartition>,
) -> Result<ProcessPriorityHandle> {
    let listener = crate::unix_socket::bind_fresh(path).context("bind process-priority socket")?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .context("restrict process-priority socket")?;
    crate::broker_credentials::assign_socket_owner(path, session_uid)
        .context("assign process-priority socket to the desktop user")?;
    // A machine whose cores cannot be dedicated — or a session whose
    // background-work partition is currently unavailable — still changes
    // process priorities.
    let initial_dedications = match cpus {
        Some(cpus) => start_dedications(cpus),
        None => {
            info!(
                event = "dedicated_cores_deferred",
                "background-work CPU partition is unavailable; process niceness remains active until background work recovers"
            );
            None
        }
    };
    let dedications = Arc::new(Mutex::new(initial_dedications));
    let shared_dedications = Arc::clone(&dedications);

    thread::Builder::new()
        .name("seeddesk-process-priority".to_owned())
        .spawn(move || serve_process_priority(&listener, session_uid, &shared_dedications))
        .context("start process-priority listener")?;
    info!(
        event = "process_priority_control_ready",
        highest_nice = crate::process_priority::HIGHEST_PRIORITY_NICE,
        "the desktop user's programs may change the scheduling priority of the desktop user's processes"
    );
    Ok(ProcessPriorityHandle { dedications })
}

/// Answers the process-priority requests made on `listener` until it can no
/// longer accept: only an error other than a full descriptor table ends it.
pub(super) fn serve_process_priority(
    listener: &UnixListener,
    session_uid: u32,
    dedications: &Mutex<Option<Arc<DedicationService>>>,
) {
    let mut refusals = AcceptRefusals::new();
    loop {
        match accept_on_listener_thread(&mut refusals, || listener.accept(), None) {
            Accepted::Connection {
                value: (mut stream, _),
                ..
            } => {
                let active = dedications
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                answer_request(&mut stream, session_uid, active.as_deref());
                end_socket(&stream);
            }
            Accepted::Paused { .. } => {}
            Accepted::Failed(error) => {
                error!(event = "process_priority_accept_failed", %error);
                break;
            }
        }
    }
}

struct Dedications {
    cores: DedicatedCores<SystemHierarchy>,
    watched: BTreeMap<u64, Arc<OwnedFd>>,
}

pub(super) struct DedicationService {
    state: Mutex<Dedications>,
    /// Written to whenever `watched` changes, so the watcher waits on what it
    /// holds now.
    wake: OwnedFd,
}

impl DedicationService {
    fn lock(&self) -> std::sync::MutexGuard<'_, Dedications> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake_watcher(&self) {
        let one = 1_u64.to_ne_bytes();
        // SAFETY: an eventfd takes an eight-byte count from a valid buffer.
        let _ = unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
    }
}

/// The dedications this broker can make, and the thread that gives their
/// cores back when their processes end; nothing on a machine that cannot
/// spare a core.
fn start_dedications(cpus: &BackgroundCpuPartition) -> Option<Arc<DedicationService>> {
    let map = match CoreMap::discover(Path::new(CPU_SYSFS_ROOT), cpus) {
        Ok(map) if map.most_dedicated() > 0 => map,
        Ok(_) => {
            info!(
                event = "dedicated_cores_unavailable",
                "this machine has too few cores to dedicate any to one program"
            );
            return None;
        }
        Err(error) => {
            warn!(
                event = "dedicated_cores_unavailable",
                error = %format_args!("{error:#}"),
                "programs keep sharing every core"
            );
            return None;
        }
    };
    // SAFETY: eventfd takes two integers and returns a new descriptor or -1.
    let wake = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if wake < 0 {
        warn!(
            event = "dedicated_cores_unavailable",
            error = %io::Error::last_os_error(),
            "programs keep sharing every core"
        );
        return None;
    }
    // SAFETY: eventfd returned this new descriptor, owned by nobody else.
    let wake = unsafe { OwnedFd::from_raw_fd(wake) };
    let most = map.most_dedicated();
    let background = background_work_control_group()
        .strip_prefix("/sys/fs/cgroup")
        .map(|group| format!("/{}", group.display()))
        .unwrap_or_default();
    let service = Arc::new(DedicationService {
        state: Mutex::new(Dedications {
            cores: DedicatedCores::new(SystemHierarchy::new(), map, background),
            watched: BTreeMap::new(),
        }),
        wake,
    });
    let watcher = Arc::clone(&service);
    if let Err(error) = thread::Builder::new()
        .name("seeddesk-dedicated-cores".to_owned())
        .spawn(move || watch_dedications(&watcher))
    {
        warn!(
            event = "dedicated_cores_unavailable",
            %error,
            "programs keep sharing every core"
        );
        return None;
    }
    info!(
        event = "dedicated_cores_ready",
        most_dedicated_cores = most,
        "the desktop user's programs may be given whole cores of their own until they end"
    );
    Some(service)
}

fn watch_dedications(service: &DedicationService) {
    loop {
        let watched = service
            .lock()
            .watched
            .iter()
            .map(|(number, pidfd)| (*number, Arc::clone(pidfd)))
            .collect::<Vec<_>>();
        let mut descriptors = std::iter::once(service.wake.as_raw_fd())
            .chain(watched.iter().map(|(_, pidfd)| pidfd.as_raw_fd()))
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect::<Vec<_>>();
        let count = libc::nfds_t::try_from(descriptors.len()).unwrap_or(libc::nfds_t::MAX);
        // SAFETY: every descriptor in the array is open for the call: the
        // wake descriptor lives in `service`, each pidfd in `watched`.
        let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), count, -1) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            error!(
                event = "dedicated_cores_watch_failed",
                %error,
                "cores dedicated from now on stay dedicated until SeedDesk ends"
            );
            return;
        }
        if descriptors[0].revents != 0 {
            let mut count = [0_u8; 8];
            // SAFETY: an eventfd yields its eight-byte count into a valid
            // buffer; a nonblocking one that is empty refuses instead.
            let _ = unsafe {
                libc::read(
                    service.wake.as_raw_fd(),
                    count.as_mut_ptr().cast(),
                    count.len(),
                )
            };
        }
        for ((number, _), descriptor) in watched.iter().zip(&descriptors[1..]) {
            if descriptor.revents == 0 {
                continue;
            }
            let mut state = service.lock();
            if state.watched.remove(number).is_none() {
                continue;
            }
            let pid = state
                .cores
                .dedication(*number)
                .map(|dedication| dedication.pid);
            match state.cores.ended(*number) {
                Ok(()) => info!(
                    event = "dedicated_cores_returned",
                    dedication = number,
                    pid,
                    background_cpus = %state.cores.background_cpus(),
                    "a program that had cores of its own ended, and they are everyone's again"
                ),
                Err(refused) => warn!(
                    event = "dedicated_cores_return_failed",
                    dedication = number,
                    pid,
                    outcome = ?refused.outcome,
                    detail = %refused.detail,
                    "the cores stay dedicated to what the program left until SeedDesk ends"
                ),
            }
        }
    }
}

fn answer_request(
    stream: &mut UnixStream,
    session_uid: u32,
    dedications: Option<&DedicationService>,
) {
    let caller = match unix_peer_credentials(stream) {
        Ok(credentials) => credentials,
        Err(error) => {
            warn!(event = "process_priority_caller_unknown", %error);
            let _ = answer(stream, PriorityOutcome::Failed);
            return;
        }
    };
    if caller.uid != session_uid {
        warn!(
            event = "process_priority_caller_refused",
            caller_uid = caller.uid,
            "only the desktop user's programs may change a process's priority"
        );
        let _ = answer(stream, PriorityOutcome::Failed);
        return;
    }
    let bytes = read_request_bytes(stream);
    if let Some(request) = bytes.as_ref().and_then(PriorityRequest::decode) {
        answer_priority_request(stream, caller.pid, request, session_uid);
        return;
    }
    if bytes
        .as_ref()
        .is_some_and(|bytes| bytes[..4] == DEDICATED_CORES_REQUEST_MAGIC)
    {
        let request = bytes.as_ref().and_then(CoresRequest::decode);
        answer_cores_request(stream, caller.pid, request, session_uid, dedications);
        return;
    }
    warn!(
        event = "process_priority_request_malformed",
        caller_pid = caller.pid
    );
    let _ = answer(stream, PriorityOutcome::Malformed);
}

fn answer_priority_request(
    stream: &mut UnixStream,
    caller_pid: i32,
    request: PriorityRequest,
    session_uid: u32,
) {
    let outcome = carry_out(request, session_uid, Path::new("/proc"));
    info!(
        event = "process_priority_request",
        caller_pid,
        pid = request.pid,
        nice = request.nice,
        outcome = ?outcome
    );
    if let Err(error) = answer(stream, outcome) {
        warn!(event = "process_priority_response_failed", %error);
    }
}

fn answer_cores_request(
    stream: &mut UnixStream,
    caller_pid: i32,
    request: Option<CoresRequest>,
    session_uid: u32,
    dedications: Option<&DedicationService>,
) {
    let answered = match (request, dedications) {
        (None, _) => {
            warn!(event = "dedicated_cores_request_malformed", caller_pid);
            CoresAnswer::refused(CoresOutcome::Malformed)
        }
        (Some(_), None) => CoresAnswer::refused(CoresOutcome::Unavailable),
        (Some(request), Some(service)) => {
            let answered = carry_out_cores(request, session_uid, service);
            info!(
                event = "dedicated_cores_request",
                caller_pid,
                pid = request.pid,
                wanted = ?request.wanted,
                outcome = ?answered.outcome,
                held = answered.held,
                most = answered.most
            );
            answered
        }
    };
    if let Err(error) = stream.write_all(&answered.encode()) {
        warn!(event = "dedicated_cores_response_failed", %error);
    }
}

fn carry_out_cores(
    request: CoresRequest,
    session_uid: u32,
    service: &DedicationService,
) -> CoresAnswer {
    if request.wanted == Wanted::Ask {
        return service
            .lock()
            .cores
            .answer(request.pid, CoresOutcome::Applied);
    }
    let pidfd = match pin(
        request.pid,
        request.start_ticks,
        session_uid,
        Path::new("/proc"),
    ) {
        Ok(pidfd) => pidfd,
        Err(outcome) => return CoresAnswer::refused(cores_outcome(outcome)),
    };
    let mut state = service.lock();
    let carried = match request.wanted {
        Wanted::Ask => Ok(None),
        Wanted::GiveBack => state.cores.give_back(request.pid).map(|()| None),
        Wanted::Cores(count) => state
            .cores
            .dedicate(request.pid, request.start_ticks, count),
    };
    let outcome = match carried {
        Ok(made) => {
            if let Some(number) = made {
                state.watched.insert(number, Arc::new(pidfd));
            }
            let Dedications { cores, watched } = &mut *state;
            watched.retain(|number, _| cores.dedication(*number).is_some());
            service.wake_watcher();
            CoresOutcome::Applied
        }
        Err(refused) => {
            warn!(
                event = "dedicated_cores_refused",
                pid = request.pid,
                outcome = ?refused.outcome,
                detail = %refused.detail
            );
            refused.outcome
        }
    };
    state.cores.answer(request.pid, outcome)
}

/// The answer to a request about cores for a process a priority request would
/// have been refused for.
const fn cores_outcome(outcome: PriorityOutcome) -> CoresOutcome {
    match outcome {
        PriorityOutcome::Applied => CoresOutcome::Applied,
        PriorityOutcome::Gone => CoresOutcome::Gone,
        PriorityOutcome::NotYours => CoresOutcome::NotYours,
        PriorityOutcome::BackgroundWork => CoresOutcome::BackgroundWork,
        PriorityOutcome::Malformed => CoresOutcome::Malformed,
        PriorityOutcome::Failed => CoresOutcome::Failed,
    }
}

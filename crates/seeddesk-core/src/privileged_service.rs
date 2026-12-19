//! Client of the fixed host-package service. Broker policy stays
//! with their callers; this protocol contains no paths or account identifiers.

use std::{
    io::{self, Read, Write},
    os::fd::{AsRawFd, OwnedFd, RawFd},
    os::unix::net::UnixStream,
    path::Path,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::Duration,
};

pub const SOCKET_PATH: &str = crate::locations::PRIVILEGED_SERVICE_SOCKET_PATH;
pub const REPAIR: &str = "Run sudo make run-fast to install SeedDesk's fixed privileged service.";
const TIMEOUT: Duration = Duration::from_secs(1);
/// No client timeout on startup probe; the supervisor enforces the startup free-time budget.
const STARTUP_BOUND: Option<Duration> = None;
const PROBE: u8 = 1;
const ENROLL: u8 = 2;
const PRIORITY: u8 = 3;
const CENSUS: u8 = 4;
const PROCESS_IO: u8 = 5;
const BROKER_EXIT_REPORT: u8 = 6;
const ROOT_STATE_READY: u8 = 8;
/// The bound of one broker exit's device-holder record.
pub const MAX_EXIT_REPORT: usize = 128 * 1024;
const MAX_DOCUMENT: usize = 8 * 1024 * 1024;
static BACKGROUND_READY_ACCOUNT: AtomicU32 = AtomicU32::new(0);
static BACKGROUND_GROUP_AVAILABLE: AtomicBool = AtomicBool::new(true);

/// Record whether the broker has validated and adopted the session's
/// background-work control group. Application launch advertisement requires
/// both a live privileged service and a validated background group.
pub fn set_background_group_available(available: bool) {
    BACKGROUND_GROUP_AVAILABLE.store(available, Ordering::Relaxed);
}

/// Refreshed off the event loop by the census worker. Launch construction
/// never waits for a service socket or performs filesystem I/O.
pub fn background_ready_for(uid: u32) -> bool {
    BACKGROUND_GROUP_AVAILABLE.load(Ordering::Relaxed)
        && uid != 0
        && BACKGROUND_READY_ACCOUNT.load(Ordering::Relaxed) == uid
}

pub fn refresh_background_ready(uid: u32) {
    BACKGROUND_READY_ACCOUNT.store(if ready_for(uid) { uid } else { 0 }, Ordering::Relaxed);
}

fn header(operation: u8, nice: i32, start: u64) -> [u8; 20] {
    let mut bytes = [0; 20];
    bytes[..4].copy_from_slice(b"SDV1");
    bytes[4] = operation;
    bytes[8..12].copy_from_slice(&nice.to_le_bytes());
    bytes[12..].copy_from_slice(&start.to_le_bytes());
    bytes
}

fn connect() -> io::Result<UnixStream> {
    connect_at(
        Path::new(SOCKET_PATH),
        Some(TIMEOUT),
        crate::system::owner_is_immutable_root,
    )
}

/// Connect to the service at `path`, whose server `trusted` must accept;
/// `bound` limits the connection and each read and write, or nothing does.
fn connect_at(
    path: &Path,
    bound: Option<Duration>,
    trusted: fn(u32) -> bool,
) -> io::Result<UnixStream> {
    let stream = match bound {
        // login bound: the short bound of requests made while the desktop
        // runs; a broker's startup probe passes none (`STARTUP_BOUND`).
        Some(bound) => crate::unix_socket::connect_with_timeout(path, bound)?,
        None => UnixStream::connect(path)?,
    };
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of_val(&credentials) as libc::socklen_t;
    // The fixed socket is in a root-owned directory; authenticate its server
    // as well, including an unmapped root in a caller's user namespace.
    let read = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(credentials).cast(),
            &mut length,
        )
    };
    if read != 0 {
        return Err(io::Error::last_os_error());
    }
    if !trusted(credentials.uid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "privileged service is not root-owned",
        ));
    }
    // login bound: as the connection's above; a broker's startup probe
    // passes `STARTUP_BOUND`, None, and waits for the answer or the end.
    stream.set_read_timeout(bound)?;
    // login bound: as the read's.
    stream.set_write_timeout(bound)?;
    Ok(stream)
}

pub fn request(
    operation: u8,
    nice: i32,
    start: u64,
    descriptors: &[RawFd],
) -> io::Result<UnixStream> {
    if descriptors.len() > 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many privileged request descriptors",
        ));
    }
    let mut stream = connect()?;
    let bytes = header(operation, nice, start);
    if !descriptors.is_empty() {
        let mut vector = libc::iovec {
            iov_base: bytes.as_ptr().cast_mut().cast(),
            iov_len: bytes.len(),
        };
        // Word alignment is required for cmsghdr. Room for the bounded
        // descriptor payload on both 32- and 64-bit hosts.
        let mut control = [0usize; 8];
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut vector;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        let descriptor_bytes = u32::try_from(std::mem::size_of_val(descriptors))
            .map_err(|_| io::Error::other("descriptor payload too large"))?;
        message.msg_controllen = unsafe { libc::CMSG_SPACE(descriptor_bytes) } as usize;
        // SAFETY: control is aligned, initialized and larger than CMSG_SPACE;
        // the message and payload remain alive for sendmsg.
        let written = unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&message);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(descriptor_bytes) as usize;
            std::ptr::copy_nonoverlapping(
                descriptors.as_ptr(),
                libc::CMSG_DATA(cmsg).cast::<RawFd>(),
                descriptors.len(),
            );
            libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL)
        };
        if written < 0 {
            return Err(io::Error::last_os_error());
        }
        let written =
            usize::try_from(written).map_err(|_| io::Error::other("invalid request length"))?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "privileged request was not sent",
            ));
        }
        stream.write_all(&bytes[written..])?;
    } else {
        stream.write_all(&bytes)?;
    }
    Ok(stream)
}

fn outcome(stream: &mut UnixStream) -> io::Result<crate::process_priority::PriorityOutcome> {
    let mut byte = [0];
    stream.read_exact(&mut byte)?;
    crate::process_priority::PriorityOutcome::from_byte(byte[0]).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown privileged service outcome",
        )
    })
}

/// Record programs holding seat display/input devices when this login's broker `pid` exited with
/// raw wait `status` (bounded; `None` if nothing recorded).
/// The service verifies the login record itself; `pid`, `status`, and `watchdog` only describe the
/// record.
pub fn broker_exit_report(pid: u32, status: i32, watchdog: bool) -> io::Result<Option<Vec<u8>>> {
    let mut stream = request(BROKER_EXIT_REPORT, 0, u64::from(pid), &[])?;
    let mut payload = status.to_le_bytes().to_vec();
    payload.push(u8::from(watchdog));
    stream.write_all(&payload)?;
    // login bound: the report of a broker that already ended.
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut bytes = Vec::new();
    (&mut stream)
        .take(MAX_EXIT_REPORT as u64 + 2)
        .read_to_end(&mut bytes)?;
    match bytes.split_first() {
        Some((1, report)) if report.len() <= MAX_EXIT_REPORT && !report.is_empty() => {
            Ok(Some(report.to_vec()))
        }
        Some((2, [])) => Ok(None),
        Some((code, _)) => Err(io::Error::other(format!(
            "the privileged service refused the exit record (outcome {code})"
        ))),
        None => Err(io::Error::other("the privileged service answered nothing")),
    }
}

/// Whether the installed service serves this desktop account, answered
/// within the client's short bound; any failure reads as "no". The account
/// comes back from package provenance; it is never sent as authority.
pub fn ready_for(uid: u32) -> bool {
    connect()
        .and_then(|stream| probe(stream, uid))
        .unwrap_or(false)
}

/// Whether the installed service serves this desktop account, for a
/// broker's start: the answer is waited for until the service gives it, or
/// its end of the connection closes, or no service listens. The error says
/// which.
pub fn serves(uid: u32) -> io::Result<bool> {
    serves_at(
        Path::new(SOCKET_PATH),
        uid,
        crate::system::owner_is_immutable_root,
    )
}

fn serves_at(path: &Path, uid: u32, trusted: fn(u32) -> bool) -> io::Result<bool> {
    probe(connect_at(path, STARTUP_BOUND, trusted)?, uid)
}

fn probe(mut stream: UnixStream, uid: u32) -> io::Result<bool> {
    stream.write_all(&header(PROBE, 0, 0))?;
    if outcome(&mut stream)? != crate::process_priority::PriorityOutcome::Applied {
        return Ok(false);
    }
    let mut account = [0; 4];
    stream.read_exact(&mut account)?;
    Ok(u32::from_le_bytes(account) == uid)
}

/// Enroll only this process through the fixed service's kernel peer proof.
/// No legacy listener, login selector or numeric target is forwarded.
pub fn enroll_self() -> io::Result<crate::process_priority::PriorityOutcome> {
    let target = crate::process_priority::open_pidfd(std::process::id())?;
    outcome(&mut request(ENROLL, 0, 0, &[target.as_raw_fd()])?)
}

pub fn priority(
    target: &OwnedFd,
    start: u64,
    nice: i32,
) -> io::Result<crate::process_priority::PriorityOutcome> {
    outcome(&mut request(PRIORITY, nice, start, &[target.as_raw_fd()])?)
}

/// The fixed, content-free census exception: no target or file is requested.
pub fn process_io() -> io::Result<Vec<u8>> {
    let mut stream = request(CENSUS, 0, 0, &[])?;
    if outcome(&mut stream)? != crate::process_priority::PriorityOutcome::Applied {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "I/O census refused",
        ));
    }
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_DOCUMENT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "I/O census too large",
        ));
    }
    let mut document = vec![0; length];
    stream.read_exact(&mut document)?;
    Ok(document)
}

/// Fresh, content-free storage counters for the VM performance sampler.
/// The service enforces account and login/background-group authorization.
pub fn process_io_for(target: &OwnedFd, start: u64) -> io::Result<(u64, u64)> {
    let mut stream = request(PROCESS_IO, 0, start, &[target.as_raw_fd()])?;
    if outcome(&mut stream)? != crate::process_priority::PriorityOutcome::Applied {
        return Err(io::Error::other("process I/O counters unavailable"));
    }
    let mut bytes = [0; 32];
    stream.read_exact(&mut bytes)?;
    let value = |offset| {
        u64::from_le_bytes(
            bytes[offset..offset + 8]
                .try_into()
                .expect("fixed counter field"),
        )
    };
    if value(0) != start {
        return Err(io::Error::other("process I/O identity changed"));
    }
    Ok((value(8), value(16).saturating_sub(value(24))))
}

fn validate_root_state_id(root_state_id: &str) -> io::Result<()> {
    if root_state_id.len() == 64
        && root_state_id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "root state id must be 64 lowercase hexadecimal characters",
        ))
    }
}

fn root_state_ready_on(
    stream: &mut UnixStream,
    root_state_id: &str,
) -> io::Result<crate::process_priority::PriorityOutcome> {
    stream.write_all(root_state_id.as_bytes())?;
    // login bound: op 8 heartbeat lock wait is bounded to 10 s on the service side.
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    outcome(stream)
}

/// Record a `READY=1` heartbeat for `root_state_id` through the fixed
/// privileged service (operation 8). The service verifies the caller's login
/// scope and confirms `/var/lib/seeddesk/current-root-state-id` still matches.
pub fn root_state_ready(
    root_state_id: &str,
) -> io::Result<crate::process_priority::PriorityOutcome> {
    validate_root_state_id(root_state_id)?;
    let mut stream = request(ROOT_STATE_READY, 0, 0, &[])?;
    root_state_ready_on(&mut stream, root_state_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The product tests are deterministic Rust tests. The installed helper is
    // exercised on input documents and scratch proc trees, with kernel writes
    // replaced by a recording function. No root service or machine is needed.

    #[test]
    fn protocol_is_versioned_and_contains_no_process_number_or_account() {
        assert_eq!(
            header(ENROLL, 0, 0),
            *b"SDV1\x02\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"
        );
        let bytes = header(PRIORITY, -10, 999);
        assert_eq!(i32::from_le_bytes(bytes[8..12].try_into().unwrap()), -10);
        assert_eq!(u64::from_le_bytes(bytes[12..].try_into().unwrap()), 999);
    }

    fn answer_for(uid: u32) -> (UnixStream, UnixStream) {
        let (client, mut server) = UnixStream::pair().unwrap();
        let mut answer = vec![crate::process_priority::PriorityOutcome::Applied as u8];
        answer.extend_from_slice(&uid.to_le_bytes());
        server.write_all(&answer).unwrap();
        (client, server)
    }

    #[test]
    fn a_starting_broker_leaves_the_service_connection_unbounded() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("privileged.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        // Connecting to the listener's backlog needs no scheduled server.
        // Inspect the configured kernel socket bounds directly: waiting
        // several real seconds would make this regression depend on a clock.
        let client = connect_at(&path, STARTUP_BOUND, |_| true).unwrap();
        assert_eq!(client.read_timeout().unwrap(), None);
        assert_eq!(client.write_timeout().unwrap(), None);
    }

    #[test]
    fn a_starting_broker_accepts_the_complete_services_answer() {
        let (client, mut server) = answer_for(4242);
        assert!(probe(client, 4242).unwrap());
        let mut sent = [0; 20];
        server.read_exact(&mut sent).unwrap();
        assert_eq!(sent, header(PROBE, 0, 0));
    }

    #[test]
    fn a_service_that_ends_or_is_absent_or_serves_another_account_is_said_so() {
        let (client, server) = UnixStream::pair().unwrap();
        // Keep its read side open so the probe is sent, but end its answer.
        server.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(
            probe(client, 4242).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let folder = tempfile::tempdir().unwrap();
        let absent = serves_at(&folder.path().join("absent.sock"), 4242, |_| true).unwrap_err();
        assert_eq!(absent.kind(), io::ErrorKind::NotFound);
        let (client, _server) = answer_for(7);
        assert!(!probe(client, 4242).unwrap());
    }

    #[test]
    fn root_state_ready_validates_id_and_speaks_operation_8_wire() {
        assert_eq!(
            root_state_ready("not-a-valid-id").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            root_state_ready(&"A".repeat(64)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let id = "a".repeat(64);
        assert_eq!(
            header(ROOT_STATE_READY, 0, 0),
            *b"SDV1\x08\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"
        );
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let expected = id.clone();
        let handle = std::thread::spawn(move || {
            let mut body = [0u8; 64];
            server.read_exact(&mut body).unwrap();
            assert_eq!(body, expected.as_bytes());
            server
                .write_all(&[crate::process_priority::PriorityOutcome::Applied as u8])
                .unwrap();
        });
        assert_eq!(
            root_state_ready_on(&mut client, &id).unwrap(),
            crate::process_priority::PriorityOutcome::Applied
        );
        assert_eq!(
            client.read_timeout().unwrap(),
            Some(Duration::from_secs(15))
        );
        handle.join().unwrap();

        let (mut client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut body = [0u8; 64];
            server.read_exact(&mut body).unwrap();
            server
                .write_all(&[crate::process_priority::PriorityOutcome::Gone as u8])
                .unwrap();
        });
        assert_eq!(
            root_state_ready_on(&mut client, &id).unwrap(),
            crate::process_priority::PriorityOutcome::Gone
        );
        handle.join().unwrap();
    }
}

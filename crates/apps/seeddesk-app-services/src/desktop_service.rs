//! Bounded, credential-bearing request path from a repository app to the active desktop generation;
//! the broker authenticates the process on this socket and hands requests to generation policy.
//! This client handles only the generic packet boundary, while each service module owns its typed
//! body and answer.

mod subscription;
pub use subscription::{
    subscription_pair, CancelableSubscription, SubscriptionCancel, SubscriptionError,
    SubscriptionToken,
};

use std::fmt;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use rustix::fd::{AsFd, BorrowedFd, OwnedFd};
use rustix::io::Errno;
use rustix::net::sockopt::{set_socket_timeout, Timeout};
use rustix::net::{
    connect, recv, send, shutdown, socket_with, AddressFamily, RecvFlags, SendFlags, Shutdown,
    SocketAddrUnix, SocketFlags, SocketType,
};

/// Distinguishes StillWorking (desktop received the request and the timeout is only caller patience
/// while the machine is busy) from Unreachable (nothing took the request or the reply was invalid,
/// so retrying makes the same call again).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NoAnswer {
    /// The whole request reached the desktop and SERVICE_TIMEOUT ran out before an answer; whether
    /// it executed is unknown, so callers that can safely query state should ask the desktop where
    /// things stand rather than surfacing this to the user.
    StillWorking(String),
    /// No desktop took the request, or what came back was not an answer.
    Unreachable(String),
}

impl NoAnswer {
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::StillWorking(reason) | Self::Unreachable(reason) => reason,
        }
    }
}

impl fmt::Display for NoAnswer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.reason())
    }
}

const SERVICE_MAGIC: &[u8; 8] = b"SDSVC002";
const SERVICE_HEADER_BYTES: usize = 24;
const MAX_SERVICE_BODY_BYTES: usize = 64 * 1024;
const SERVICE_TIMEOUT: Duration = Duration::from_secs(4);

/// Whether this login session advertises SeedDesk's desktop services.
/// This is a capability hint, never authentication: every request still
/// crosses the credential-bearing relay and may be refused there.
pub fn advertised() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
        desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("SeedDesk"))
    })
}

fn encoded_packet(body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() > MAX_SERVICE_BODY_BYTES {
        return Err("the desktop request is too large".to_owned());
    }
    let mut packet = Vec::with_capacity(SERVICE_HEADER_BYTES + body.len());
    packet.extend_from_slice(SERVICE_MAGIC);
    packet.extend_from_slice(
        &u32::try_from(body.len())
            .map_err(|_| "the desktop request is too large")?
            .to_le_bytes(),
    );
    // No descriptor, no delegated origin, and all reserved fields clear.
    packet.extend_from_slice(&[0; 12]);
    packet.extend_from_slice(body);
    Ok(packet)
}

fn decoded_answer(packet: &[u8]) -> Result<&[u8], String> {
    if packet.len() < SERVICE_HEADER_BYTES
        || &packet[..SERVICE_MAGIC.len()] != SERVICE_MAGIC
        || packet[12..SERVICE_HEADER_BYTES]
            .iter()
            .any(|byte| *byte != 0)
    {
        return Err("the desktop returned an invalid answer".to_owned());
    }
    let body_bytes = u32::from_le_bytes(
        packet[8..12]
            .try_into()
            .expect("the length field has four bytes"),
    ) as usize;
    if body_bytes > MAX_SERVICE_BODY_BYTES
        || SERVICE_HEADER_BYTES.checked_add(body_bytes) != Some(packet.len())
    {
        return Err("the desktop returned an invalid answer".to_owned());
    }
    Ok(&packet[SERVICE_HEADER_BYTES..])
}

/// Sends one request to the active desktop generation; answers may come from an older or newer
/// generation than the caller was built against. Prefer this over call when handling
/// NoAnswer::StillWorking vs Unreachable differently (e.g. querying status instead of retrying).
pub fn call_for_answer(body: &[u8]) -> Result<Vec<u8>, NoAnswer> {
    call_at(&service_address()?, body, None, Instant::now)
}

/// Sends one request without retrying under deadline, recomputing min(remaining, SERVICE_TIMEOUT)
/// (4s) before each blocking operation. Deadline expiry after sending a complete request is still
/// an unconfirmed outcome.
pub fn call_for_answer_until(body: &[u8], deadline: Instant) -> Result<Vec<u8>, NoAnswer> {
    check_deadline(Some(deadline), Instant::now(), false)?;
    call_at(&service_address()?, body, Some(deadline), Instant::now)
}

/// The desktop relay's socket in the account's own runtime directory, which
/// no other account can write to.
fn service_address() -> Result<SocketAddrUnix, NoAnswer> {
    let uid = own_uid()?;
    SocketAddrUnix::new(service_path(uid)).map_err(|error| {
        NoAnswer::Unreachable(format!("the desktop service address is invalid: {error}"))
    })
}

fn own_uid() -> Result<u32, NoAnswer> {
    Ok(fs::metadata("/proc/self")
        .map_err(|error| {
            NoAnswer::Unreachable(format!(
                "this process's user could not be identified: {error}"
            ))
        })?
        .uid())
}

fn service_path(uid: u32) -> String {
    format!("/run/user/{uid}/seeddesk-desktop-service")
}

/// Accept the connected relay only when its listener belongs to this
/// process's own account: another account could otherwise read the request
/// and choose the answer.
fn verify_owner(
    socket: &Call,
    uid: u32,
    peer_uid: impl FnOnce(&Call) -> std::io::Result<u32>,
) -> Result<(), NoAnswer> {
    let owner = peer_uid(socket).map_err(|error| {
        NoAnswer::Unreachable(format!(
            "the desktop service's account could not be identified: {error}"
        ))
    })?;
    if owner != uid {
        return Err(NoAnswer::Unreachable(
            "the desktop service socket belongs to another account".to_owned(),
        ));
    }
    Ok(())
}

fn check_deadline(deadline: Option<Instant>, now: Instant, sent: bool) -> Result<(), NoAnswer> {
    if deadline.is_some_and(|until| now >= until) {
        let reason = "the desktop request deadline ended".to_owned();
        return Err(if sent {
            NoAnswer::StillWorking(reason)
        } else {
            NoAnswer::Unreachable(reason)
        });
    }
    Ok(())
}

fn socket_budget(
    deadline: Option<Instant>,
    now: Instant,
    sent: bool,
) -> Result<Duration, NoAnswer> {
    check_deadline(deadline, now, sent)?;
    let budget = deadline.map_or(SERVICE_TIMEOUT, |until| SERVICE_TIMEOUT.min(until - now));
    // A positive sub-microsecond duration must not become a zero timeval,
    // which means an infinite socket wait. Refuse the unrepresentable tail.
    if budget < Duration::from_micros(1) {
        let reason = "too little time remains for a bounded desktop request".to_owned();
        return Err(if sent {
            NoAnswer::StillWorking(reason)
        } else {
            NoAnswer::Unreachable(reason)
        });
    }
    Ok(budget)
}

/// Shut down on drop so concurrent fork+exec child spawns cannot keep the connection alive.
struct Call(OwnedFd);

impl AsFd for Call {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let _ = shutdown(&self.0, Shutdown::Both);
    }
}

/// Where a sandbox's identity is; SeedDesk binds one into every sandbox.
const SANDBOX_IDENTITY: &str = "/.flatpak-info";
const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const RELAY_INTERFACE: &str = "org.seeddesk.portal.DesktopService";

/// Whether this program runs in a sandbox, where no socket of the desktop
/// is reachable and every request goes through the launch's portal.
fn sandboxed() -> bool {
    std::path::Path::new(SANDBOX_IDENTITY).exists()
}

/// Connects through this program's portal relay, which the broker verifies and attributes to this
/// program. Requests and answers use the same packet format as on the desktop's own socket.
fn relayed(deadline: Option<Instant>, now: &mut impl FnMut() -> Instant) -> Result<Call, NoAnswer> {
    let unreachable = |error: crate::dbus::Error| {
        NoAnswer::Unreachable(format!(
            "the desktop service relay could not be reached: {error}"
        ))
    };
    let budget = socket_budget(deadline, now(), false)?;
    let mut bus = crate::dbus::Connection::session_receiving_descriptors().map_err(unreachable)?;
    let (_, mut descriptors) = bus
        .call_receiving_descriptors(
            crate::dbus::Message::call(
                PORTAL_NAME,
                PORTAL_PATH,
                RELAY_INTERFACE,
                "Open",
                Vec::new(),
            ),
            &mut crate::dbus::NoCalls,
            budget,
        )
        .map_err(unreachable)?;
    match (descriptors.pop(), descriptors.is_empty()) {
        (Some(socket), true) => Ok(Call(socket)),
        _ => Err(NoAnswer::Unreachable(
            "the desktop service relay answered without one socket".to_owned(),
        )),
    }
}

fn send_request(
    address: &SocketAddrUnix,
    body: &[u8],
    deadline: Option<Instant>,
    now: &mut impl FnMut() -> Instant,
) -> Result<Call, NoAnswer> {
    send_with_files(address, body, deadline, now, &[])
}

fn send_with_files(
    address: &SocketAddrUnix,
    body: &[u8],
    deadline: Option<Instant>,
    now: &mut impl FnMut() -> Instant,
    files: &[fs::File],
) -> Result<Call, NoAnswer> {
    let uid = own_uid()?;
    let socket = connected(address, deadline, now)?.map_err(|error| {
        NoAnswer::Unreachable(format!("the desktop service could not be reached: {error}"))
    })?;
    // Not rustix's `socket_peercred`: from inside a sandbox the portal's
    // process is not visible, and only the account is read without its ID.
    verify_owner(&socket, uid, seeddesk_filesystem::socket_peer::peer_uid)?;
    let mut packet = encoded_packet(body).map_err(NoAnswer::Unreachable)?;
    let budget = socket_budget(deadline, now(), false)?;
    set_socket_timeout(&socket, Timeout::Send, Some(budget)).map_err(|error| {
        NoAnswer::Unreachable(format!(
            "the desktop send timeout could not be set: {error}"
        ))
    })?;
    let sent = if files.is_empty() {
        send(&socket, &packet, SendFlags::NOSIGNAL)
    } else {
        send_bundle(&socket, &mut packet, files)
    }
    .map_err(|error| {
        NoAnswer::Unreachable(format!("the desktop request could not be sent: {error}"))
    })?;
    if sent != packet.len() {
        return Err(NoAnswer::Unreachable(
            "the desktop request was only partly sent".to_owned(),
        ));
    }
    Ok(socket)
}

// Protocol allows one fd per packet, so send a socketpair carrying the queued file descriptors.
fn send_bundle(socket: &Call, packet: &mut [u8], files: &[fs::File]) -> Result<usize, Errno> {
    use rustix::net::{sendmsg, socketpair, SendAncillaryBuffer, SendAncillaryMessage};
    let send = |socket: BorrowedFd<'_>, bytes: &[u8], rights: &[BorrowedFd<'_>]| {
        let mut space =
            vec![std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(rights.len()))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !control.push(SendAncillaryMessage::ScmRights(rights)) {
            return Err(Errno::INVAL);
        }
        sendmsg(
            socket,
            &[std::io::IoSlice::new(bytes)],
            &mut control,
            SendFlags::NOSIGNAL,
        )
    };
    let (read, write) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )?;
    let rights = files.iter().map(AsFd::as_fd).collect::<Vec<_>>();
    send(write.as_fd(), &[0], &rights)?;
    packet[12] = 1;
    send(socket.as_fd(), packet, &[read.as_fd()])
}

/// Open only a regular file visible in the calling application's sandbox.
/// Never wait on a pipe or pass a writable handle to the relay.
pub fn open_call_file(path: &std::path::Path) -> std::io::Result<fs::File> {
    use rustix::fs::{Mode, OFlags};
    let file = fs::File::from(rustix::fs::open(
        path,
        OFlags::CLOEXEC | OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

fn connected(
    address: &SocketAddrUnix,
    deadline: Option<Instant>,
    now: &mut impl FnMut() -> Instant,
) -> Result<Result<Call, Errno>, NoAnswer> {
    if sandboxed() {
        return relayed(deadline, now).map(Ok);
    }
    let socket = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .map(Call)
    .map_err(|error| {
        NoAnswer::Unreachable(format!(
            "the desktop service socket could not be created: {error}"
        ))
    })?;
    let budget = socket_budget(deadline, now(), false)?;
    set_socket_timeout(&socket, Timeout::Send, Some(budget)).map_err(|error| {
        NoAnswer::Unreachable(format!(
            "the desktop service timeout could not be set: {error}"
        ))
    })?;
    Ok(connect(&socket, address).map(|()| socket))
}

fn call_at(
    address: &SocketAddrUnix,
    body: &[u8],
    deadline: Option<Instant>,
    mut now: impl FnMut() -> Instant,
) -> Result<Vec<u8>, NoAnswer> {
    let socket = send_request(address, body, deadline, &mut now)?;
    let budget = socket_budget(deadline, now(), true)?;
    set_socket_timeout(&socket, Timeout::Recv, Some(budget)).map_err(|error| {
        NoAnswer::StillWorking(format!(
            "the desktop reply timeout could not be set: {error}"
        ))
    })?;
    let mut answer = vec![0_u8; SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES];
    let (read, complete) =
        recv(&socket, answer.as_mut_slice(), RecvFlags::TRUNC).map_err(|error| {
            let reason = format!("the desktop did not answer the request: {error}");
            // The request went whole and the receive bound ran out: the
            // desktop has it and is not finished. Everything else on this
            // socket says the desktop is not there to answer at all.
            if answer_bound_ran_out(error) {
                NoAnswer::StillWorking(reason)
            } else {
                NoAnswer::Unreachable(reason)
            }
        })?;
    check_deadline(deadline, now(), true)?;
    if complete > answer.len() {
        return Err(NoAnswer::Unreachable(
            "the desktop's answer is too large".to_owned(),
        ));
    }
    answer.truncate(read);
    Ok(decoded_answer(&answer)
        .map_err(NoAnswer::Unreachable)?
        .to_vec())
}

/// SO_RCVTIMEO expiration returns EAGAIN (same as EWOULDBLOCK on Linux), not ETIMEDOUT.
const fn answer_bound_ran_out(error: Errno) -> bool {
    matches!(error, Errno::AGAIN)
}

pub fn call(body: &[u8]) -> Result<Vec<u8>, String> {
    call_for_answer(body).map_err(|error| error.reason().to_owned())
}

/// Standing connection for push services (such as app_activation): the initial request is bounded
/// like call, while waiting for subsequent messages is unbounded. Each message arrives as one whole
/// packet no larger than the relay limit.
pub struct Subscription {
    socket: Call,
    packet: Vec<u8>,
}

impl AsFd for Subscription {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

pub fn subscribe(body: &[u8]) -> Result<Subscription, String> {
    subscribe_at(
        &service_address().map_err(|error| error.reason().to_owned())?,
        body,
    )
}

fn subscribe_at(address: &SocketAddrUnix, body: &[u8]) -> Result<Subscription, String> {
    let socket = send_request(address, body, None, &mut Instant::now)
        .map_err(|error| error.reason().to_owned())?;
    Ok(Subscription {
        socket,
        packet: vec![0_u8; SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES],
    })
}

impl Subscription {
    /// Waits indefinitely for the next message; any error (closed connection, failure, or
    /// malformed/partial packet) ends the subscription permanently, so callers must re-subscribe.
    pub fn next_message(&mut self) -> Result<&[u8], String> {
        let (read, complete) = recv(&self.socket, self.packet.as_mut_slice(), RecvFlags::TRUNC)
            .map_err(|error| format!("the desktop stopped answering: {error}"))?;
        if read == 0 {
            return Err("the desktop closed the subscription".to_owned());
        }
        if complete > self.packet.len() {
            return Err("the desktop's message is too large".to_owned());
        }
        decoded_answer(&self.packet[..read])
    }

    /// Non-blocking poll for event loops: Ok(None) means the subscription is live with no message
    /// yet, while closed, invalid, or oversized packets return Err (ending the subscription, as in
    /// next_message).
    pub fn try_next_message(&mut self) -> Result<Option<&[u8]>, String> {
        let (read, complete) = match recv(
            &self.socket,
            self.packet.as_mut_slice(),
            RecvFlags::TRUNC | RecvFlags::DONTWAIT,
        ) {
            Ok(received) => received,
            Err(Errno::AGAIN) => return Ok(None),
            Err(error) => return Err(format!("the desktop stopped answering: {error}")),
        };
        if read == 0 {
            return Err("the desktop closed the subscription".to_owned());
        }
        if complete > self.packet.len() {
            return Err("the desktop's message is too large".to_owned());
        }
        decoded_answer(&self.packet[..read]).map(Some)
    }

    /// Creates a cross-thread HangUp handle to unblock a waiting Subscription::next_message; fails
    /// if the process cannot open more descriptors.
    pub fn hang_up_handle(&self) -> Result<HangUp, String> {
        rustix::io::fcntl_dupfd_cloexec(&self.socket, 0)
            .map(HangUp)
            .map_err(|error| format!("the subscription cannot be ended from elsewhere: {error}"))
    }
}

/// Ends one [`Subscription`] wherever it is held: the desktop sees its caller
/// leave, and a [`Subscription::next_message`] waiting on it returns with an
/// error.
pub struct HangUp(OwnedFd);

impl HangUp {
    pub fn hang_up(self) {
        let _ = shutdown(&self.0, Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_packet_round_trips_one_bounded_body() {
        let body = br#"{"service":"one","version":1}"#;
        let packet = encoded_packet(body).unwrap();
        assert_eq!(decoded_answer(&packet).unwrap(), body);
    }

    #[test]
    fn malformed_headers_and_lengths_are_refused() {
        let body = br#"{"service":"one","version":1}"#;
        let mut packet = encoded_packet(body).unwrap();
        packet[0] = b'X';
        assert!(decoded_answer(&packet).is_err());

        let mut packet = encoded_packet(body).unwrap();
        packet[8..12].copy_from_slice(&1_u32.to_le_bytes());
        assert!(decoded_answer(&packet).is_err());

        let mut packet = encoded_packet(body).unwrap();
        packet.push(0);
        assert!(decoded_answer(&packet).is_err());

        let mut packet = encoded_packet(body).unwrap();
        packet[12] = 1;
        assert!(decoded_answer(&packet).is_err());
    }
    /// The relay is the account's runtime-directory file and nothing else, so
    /// a sandbox that hides that directory has no other name to reach it by.
    #[test]
    fn the_relay_is_only_the_accounts_runtime_directory_file() {
        let relay = SocketAddrUnix::new(service_path(1000)).unwrap();
        assert_eq!(
            relay.path_bytes(),
            Some(&b"/run/user/1000/seeddesk-desktop-service"[..])
        );
        assert!(relay.abstract_name().is_none());
    }

    #[test]
    fn a_relay_another_account_listens_on_receives_nothing() {
        let (socket, _peer) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        let socket = Call(socket);
        assert!(verify_owner(&socket, 1000, |_| Ok(1000)).is_ok());
        let refused = verify_owner(&socket, 1000, |_| Ok(1001)).unwrap_err();
        assert_eq!(
            refused.reason(),
            "the desktop service socket belongs to another account"
        );
    }

    /// A sandboxed program is in a process ID namespace of its own, where the
    /// kernel has no number for the portal's process and reports its ID as 0.
    /// The account is known all the same, and the request is sent.
    #[test]
    fn a_request_is_sent_to_a_relay_whose_process_is_not_visible() {
        const SOCKET: &str = "SEEDDESK_TEST_RELAY_OUTSIDE_PID_NAMESPACE";
        const BODY: &[u8] = br#"{"service":"file_question","version":1}"#;
        if let Some(path) = std::env::var_os(SOCKET) {
            // The first process of a namespace sees nothing that runs outside it.
            assert_eq!(std::process::id(), 1);
            let address = SocketAddrUnix::new(std::path::PathBuf::from(path)).unwrap();
            send_request(&address, BODY, None, &mut Instant::now).unwrap();
            return;
        }
        let directory = crate::test_support::Directory::new("relay-account");
        let path = directory.join("relay");
        let listener = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .unwrap();
        rustix::net::bind(&listener, &SocketAddrUnix::new(&path).unwrap()).unwrap();
        rustix::net::listen(&listener, 1).unwrap();
        let output = std::process::Command::new("/usr/bin/unshare")
            .args([
                "--user",
                "--map-current-user",
                "--pid",
                "--fork",
                "--kill-child",
                "--",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "desktop_service::tests::a_request_is_sent_to_a_relay_whose_process_is_not_visible",
            ])
            .env(SOCKET, &path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let accepted = rustix::net::accept(&listener).unwrap();
        let mut packet = [0; 256];
        let (read, _) = recv(&accepted, &mut packet[..], RecvFlags::DONTWAIT).unwrap();
        assert_eq!(packet[..read], encoded_packet(BODY).unwrap());
    }

    #[track_caller]
    pub(super) fn listener() -> (rustix::fd::OwnedFd, SocketAddrUnix) {
        let listener = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .unwrap();
        let address =
            SocketAddrUnix::new_abstract_name(&crate::user_service_socket::autobind(&listener))
                .unwrap();
        rustix::net::listen(&listener, 1).unwrap();
        (listener, address)
    }

    /// Reads EOF once the caller disconnects; the caller calls shutdown on drop so the connection
    /// ends even while a child forked by another concurrent test still holds a duplicated fd.
    fn end_of_file(peer: &rustix::fd::OwnedFd) -> usize {
        let mut packet = [0; 64];
        match recv(peer, &mut packet, RecvFlags::DONTWAIT) {
            Ok((read, _)) => read,
            Err(error) => panic!("the caller's socket is not at an end of file: {error}"),
        }
    }

    fn receive_body(peer: &rustix::fd::OwnedFd) -> Vec<u8> {
        let mut packet = vec![0; SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES];
        let (read, complete) = recv(
            peer,
            packet.as_mut_slice(),
            RecvFlags::DONTWAIT | RecvFlags::TRUNC,
        )
        .unwrap();
        assert_eq!(read, complete);
        packet.truncate(read);
        decoded_answer(&packet).unwrap().to_vec()
    }

    #[test]
    fn expired_request_never_connects_and_expiry_after_connect_never_sends() {
        let (listener, address) = listener();
        let start = Instant::now();
        let result = call_at(&address, b"mutate-once", Some(start), || start);
        assert!(matches!(result, Err(NoAnswer::Unreachable(_))));
        assert_eq!(rustix::net::accept(&listener).unwrap_err(), Errno::AGAIN);
        let mut reads = 0;
        let result = call_at(
            &address,
            b"mutate-once",
            Some(start + Duration::from_secs(1)),
            || {
                reads += 1;
                if reads == 1 {
                    start
                } else {
                    start + Duration::from_secs(1)
                }
            },
        );
        assert!(matches!(result, Err(NoAnswer::Unreachable(_))));
        let peer = rustix::net::accept(&listener).unwrap();
        let mut packet = [0; 64];
        assert_eq!(recv(&peer, &mut packet, RecvFlags::DONTWAIT).unwrap().0, 0);
    }

    #[test]
    fn sent_request_remains_unconfirmed_when_its_receive_budget_expires() {
        let (listener, address) = listener();
        let start = Instant::now();
        let mut reads = 0;
        let result = call_at(
            &address,
            b"mutate-once",
            Some(start + Duration::from_secs(1)),
            || {
                reads += 1;
                if reads < 3 {
                    start
                } else {
                    start + Duration::from_secs(1)
                }
            },
        );
        assert!(matches!(result, Err(NoAnswer::StillWorking(_))));
        let peer = rustix::net::accept(&listener).unwrap();
        assert_eq!(receive_body(&peer), b"mutate-once");
        assert_eq!(end_of_file(&peer), 0, "nothing is ever replayed");
        // No second connection was ever made, so non-blocking AGAIN is deterministic.
        assert_eq!(rustix::net::accept(&listener).unwrap_err(), Errno::AGAIN);
    }

    fn connected_caller(address: &SocketAddrUnix) -> OwnedFd {
        let caller = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        connect(&caller, address).unwrap();
        send_message(&caller, b"held-open");
        caller
    }

    #[test]
    fn a_caller_only_closed_stays_open_while_a_fork_holds_its_socket() {
        // Something else holds a copy of the caller's socket, exactly as a
        // child forked by another test in this process would for the moment
        // between its fork and its exec. A socket merely closed is not ended.
        let (listener, address) = listener();
        let caller = connected_caller(&address);
        let inherited = rustix::io::dup(&caller).unwrap();
        drop(caller);

        let peer = rustix::net::accept(&listener).unwrap();
        assert_eq!(receive_body(&peer), b"held-open");
        let mut once = [0; 64];
        assert_eq!(
            recv(&peer, &mut once, RecvFlags::DONTWAIT).unwrap_err(),
            Errno::AGAIN,
            "this is the window `Call` exists for"
        );
        drop(inherited);
    }

    #[test]
    fn a_call_that_ends_reads_as_ended_while_a_fork_holds_its_socket() {
        let (listener, address) = listener();
        let caller = Call(connected_caller(&address));
        let inherited = rustix::io::dup(&caller).unwrap();
        drop(caller);

        let peer = rustix::net::accept(&listener).unwrap();
        assert_eq!(receive_body(&peer), b"held-open");
        assert_eq!(
            end_of_file(&peer),
            0,
            "the peer sees the caller leave while a copy of its socket is still open"
        );
        drop(inherited);
    }

    #[test]
    fn buffered_answer_must_arrive_inside_the_enclosing_deadline() {
        for expired_after_read in [false, true] {
            let (listener, address) = listener();
            let start = Instant::now();
            let deadline = start + Duration::from_secs(1);
            let mut reads = 0;
            let mut peer = None;
            let result = call_at(&address, b"query", Some(deadline), || {
                reads += 1;
                if reads == 3 {
                    let connected = rustix::net::accept(&listener).unwrap();
                    assert_eq!(receive_body(&connected), b"query");
                    let reply = encoded_packet(b"owned-answer").unwrap();
                    assert_eq!(
                        send(&connected, &reply, SendFlags::NOSIGNAL).unwrap(),
                        reply.len()
                    );
                    peer = Some(connected);
                }
                if reads == 4 && expired_after_read {
                    deadline
                } else {
                    start
                }
            });
            assert_eq!(reads, 4);
            assert!(peer.is_some());
            if expired_after_read {
                assert!(matches!(result, Err(NoAnswer::StillWorking(_))));
            } else {
                assert_eq!(result.unwrap(), b"owned-answer");
            }
        }
    }

    #[test]
    fn unanswered_real_socket_uses_remaining_budget_and_never_replays() {
        let (listener, address) = listener();
        let now = Instant::now();
        let result = call_at(
            &address,
            b"mutate-once",
            Some(now + Duration::from_millis(50)),
            || now,
        );
        // No server reads or answers until after the caller has left. This is
        // a real socket timeout, with no scheduling or elapsed-time assertion.
        assert!(matches!(result, Err(NoAnswer::StillWorking(_))));
        let peer = rustix::net::accept(&listener).unwrap();
        assert_eq!(receive_body(&peer), b"mutate-once");
        assert_eq!(end_of_file(&peer), 0, "nothing is ever replayed");
        // No second connection was ever made, so non-blocking AGAIN is deterministic.
        assert_eq!(rustix::net::accept(&listener).unwrap_err(), Errno::AGAIN);
    }

    /// Cross-crate wire contract mirrored in broker test
    /// a_plain_packet_is_the_exact_bytes_the_app_crate_pins; update both together.
    #[test]
    fn the_packet_boundary_is_the_relays_exact_bytes() {
        let mut expected = b"SDSVC002".to_vec();
        expected.extend_from_slice(&[2, 0, 0, 0]);
        expected.extend_from_slice(&[0; 12]);
        expected.extend_from_slice(b"{}");
        assert_eq!(encoded_packet(b"{}").unwrap(), expected);
        assert_eq!(decoded_answer(&expected).unwrap(), b"{}");

        let largest = vec![b'x'; MAX_SERVICE_BODY_BYTES];
        let packet = encoded_packet(&largest).unwrap();
        assert_eq!(packet.len(), SERVICE_HEADER_BYTES + MAX_SERVICE_BODY_BYTES);
        assert_eq!(decoded_answer(&packet).unwrap(), largest.as_slice());
        assert!(encoded_packet(&vec![b'x'; MAX_SERVICE_BODY_BYTES + 1]).is_err());
        let mut too_long = packet;
        too_long[8..12].copy_from_slice(
            &u32::try_from(MAX_SERVICE_BODY_BYTES + 1)
                .unwrap()
                .to_le_bytes(),
        );
        too_long.push(b'x');
        assert!(decoded_answer(&too_long).is_err());
    }

    #[track_caller]
    fn send_message(peer: &rustix::fd::OwnedFd, body: &[u8]) {
        let packet = encoded_packet(body).unwrap();
        assert_eq!(
            send(peer, &packet, SendFlags::NOSIGNAL).unwrap(),
            packet.len()
        );
    }

    #[test]
    fn a_subscription_sends_one_request_and_reads_every_message_in_order() {
        let (listener, address) = listener();
        let request = br#"{"operation":"subscribe","service":"one","version":1}"#;
        let mut subscription = subscribe_at(&address, request).unwrap();
        let peer = rustix::net::accept(&listener).unwrap();
        assert_eq!(receive_body(&peer), request);

        send_message(&peer, br#"{"event":"ready","version":1}"#);
        send_message(&peer, b"");
        send_message(&peer, br#"{"event":"show","version":1,"section":"inputs"}"#);
        assert_eq!(
            subscription.next_message().unwrap(),
            br#"{"event":"ready","version":1}"#
        );
        assert_eq!(subscription.next_message().unwrap(), b"");
        assert_eq!(
            subscription.next_message().unwrap(),
            br#"{"event":"show","version":1,"section":"inputs"}"#
        );
        drop(peer);
        assert!(
            subscription.next_message().is_err(),
            "a closed desktop ends it"
        );
    }

    #[test]
    fn nonblocking_subscriptions_distinguish_waiting_messages_and_closed_connections() {
        let (listener, address) = listener();
        let mut subscription = subscribe_at(&address, b"{}").unwrap();
        let peer = rustix::net::accept(&listener).unwrap();
        assert_eq!(receive_body(&peer), b"{}");
        assert_eq!(subscription.try_next_message().unwrap(), None);
        send_message(&peer, b"first");
        send_message(&peer, b"second");
        assert_eq!(
            subscription.try_next_message().unwrap(),
            Some(b"first".as_slice())
        );
        assert_eq!(
            subscription.try_next_message().unwrap(),
            Some(b"second".as_slice())
        );
        assert_eq!(subscription.try_next_message().unwrap(), None);
        shutdown(&peer, Shutdown::Both).unwrap();
        assert!(subscription.try_next_message().is_err());
    }

    #[test]
    fn hanging_up_ends_a_subscription_another_thread_waits_on() {
        let (listener, address) = listener();
        let mut subscription = subscribe_at(&address, b"{}").unwrap();
        let peer = rustix::net::accept(&listener).unwrap();
        assert_eq!(receive_body(&peer), b"{}");
        let hang_up = subscription.hang_up_handle().unwrap();
        let waiting = std::thread::spawn(move || subscription.next_message().is_err());
        hang_up.hang_up();
        assert!(waiting.join().unwrap(), "the waiting thread is let go");
        assert_eq!(end_of_file(&peer), 0, "the desktop sees the caller leave");
    }

    #[test]
    fn a_subscription_ends_at_a_message_it_cannot_read() {
        for bad in [
            {
                let mut packet = encoded_packet(b"{}").unwrap();
                packet[..8].copy_from_slice(b"SDSVC001");
                packet
            },
            // A reserved byte set.
            {
                let mut packet = encoded_packet(b"{}").unwrap();
                packet[20] = 1;
                packet
            },
            {
                let mut packet = encoded_packet(&[b'x'; MAX_SERVICE_BODY_BYTES]).unwrap();
                packet.push(b'x');
                packet
            },
        ] {
            let (listener, address) = listener();
            let mut subscription = subscribe_at(&address, b"{}").unwrap();
            let peer = rustix::net::accept(&listener).unwrap();
            assert_eq!(receive_body(&peer), b"{}");
            assert_eq!(send(&peer, &bad, SendFlags::NOSIGNAL).unwrap(), bad.len());
            assert!(subscription.next_message().is_err());
        }
    }

    #[test]
    fn socket_budgets_never_widen_or_encode_an_infinite_zero_timeout() {
        let now = Instant::now();
        assert_eq!(socket_budget(None, now, false).unwrap(), SERVICE_TIMEOUT);
        assert_eq!(
            socket_budget(Some(now + Duration::from_secs(20)), now, false).unwrap(),
            SERVICE_TIMEOUT
        );
        assert_eq!(
            socket_budget(Some(now + Duration::from_millis(75)), now, false).unwrap(),
            Duration::from_millis(75)
        );
        assert!(socket_budget(Some(now + Duration::from_nanos(1)), now, false).is_err());
        assert!(matches!(
            socket_budget(Some(now), now, true),
            Err(NoAnswer::StillWorking(_))
        ));
    }
}

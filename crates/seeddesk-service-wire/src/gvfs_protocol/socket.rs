//! Bounded same-account transport. Authenticate before either endpoint consumes data.
use super::*;
use std::{
    io::{Read, Write},
    os::{
        fd::AsFd,
        unix::net::{SocketAddr, UnixStream},
    },
    time::Duration,
};
/// The service's socket file in the account's runtime directory; see
/// [`crate::user_service_socket`] for why it is no abstract name.
pub const SOCKET_NAME: &str = "seeddesk-session-gvfs";

pub fn socket_address() -> std::io::Result<SocketAddr> {
    crate::user_service_socket::runtime_socket_address(SOCKET_NAME)
}

pub fn listen() -> std::io::Result<std::os::unix::net::UnixListener> {
    crate::user_service_socket::listen_runtime(SOCKET_NAME)
}
pub fn peer_is(stream: &UnixStream, uid: u32) -> bool {
    seeddesk_filesystem::socket_peer::peer_uid(stream).is_ok_and(|peer| peer == uid)
}
pub fn write_packet<T: Serialize>(stream: &mut impl Write, value: &T) -> Result<(), String> {
    crate::user_service_socket::write_packet(
        stream,
        value,
        MAX_PACKET,
        "The connection message is too large.",
    )
}
pub fn read_packet<T: serde::de::DeserializeOwned>(stream: &mut impl Read) -> Result<T, String> {
    let body = crate::user_service_socket::read_packet_bytes(
        stream,
        MAX_PACKET,
        "The connection message is too large.",
    )?;
    serde_json::from_slice(&body).map_err(|_| "The connection message could not be read.".into())
}
pub fn connect() -> std::io::Result<UnixStream> {
    crate::user_service_socket::connect_runtime(SOCKET_NAME, Duration::from_secs(5))
}
pub fn call(request: &Request, clock: &impl FrameClock) -> Result<Reply, String> {
    exchange(request, None, clock)
}

/// A standing, read-only snapshot stream. Dropping or shutting down this
/// connection releases its observer in the owner immediately.
pub fn subscribe(clock: &impl FrameClock) -> Result<UnixStream, String> {
    let mut stream = connect().map_err(|error| error.to_string())?;
    write_frame(&mut stream, &Request::Subscribe, None, clock)?;
    Ok(stream)
}

/// A caller's explicit lifetime, shared through `Arc` when cancellation and
/// blocking work run on different threads. Shutdown ends inherited copies too.
pub struct Lease(UnixStream);
impl Lease {
    pub fn pair() -> Result<(Self, std::os::fd::OwnedFd), String> {
        let (caller, peer) = UnixStream::pair().map_err(|e| e.to_string())?;
        Ok((Self(caller), peer.into()))
    }
    pub fn end(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}
impl AsFd for Lease {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.end();
    }
}

const RESTART_REQUIRED: &str =
    "Restart SeedDesk to update the shared connection service, then try again.";

/// A positive probe is shared by consumers in this process, for one exact
/// service incarnation. A new observed owner discards the preceding cache.
pub fn capabilities(service: &str, clock: &impl FrameClock) -> Result<CapabilitiesReply, String> {
    static CACHE: std::sync::Mutex<Option<CapabilitiesReply>> = std::sync::Mutex::new(None);
    let mut cached = CACHE.lock().map_err(|_| RESTART_REQUIRED.to_owned())?;
    cached_capabilities(&mut cached, service, || {
        exchange(&Request::Capabilities, None, clock)
    })
}
pub(super) fn cached_capabilities(
    cached: &mut Option<CapabilitiesReply>,
    service: &str,
    probe: impl FnOnce() -> Result<CapabilitiesReply, String>,
) -> Result<CapabilitiesReply, String> {
    if !valid_epoch(service) {
        return Err(RESTART_REQUIRED.into());
    }
    if let Some(reply) = cached.as_ref().filter(|reply| reply.service == service) {
        return Ok(reply.clone());
    }
    *cached = None;
    let reply = probe().map_err(|_| RESTART_REQUIRED.to_owned())?;
    if reply.service != service
        || reply.leased_enumeration_version != 1
        || reply.reserved_mount_version != 1
    {
        return Err(RESTART_REQUIRED.into());
    }
    *cached = Some(reply.clone());
    Ok(reply)
}

/// Only initial leased enumeration accepts a scan-lifetime descriptor.
pub fn call_with_lease(
    request: &Request,
    peer: &std::os::fd::OwnedFd,
    clock: &impl FrameClock,
) -> Result<Reply, String> {
    if !matches!(request, Request::EnumerateLeased { cursor: None, .. }) {
        return Err("That folder listing cannot accept a lifetime capability.".into());
    }
    exchange(request, Some(peer), clock)
}

/// Losing this reply cannot hide a native mount: no MountReserved was sent,
/// and dropping the caller end reclaims the unused reservation.
pub fn reserve_mount_attempt(
    service: &str,
    clock: &impl FrameClock,
) -> Result<(ReservationReply, Lease), String> {
    capabilities(service, clock)?;
    let (lease, peer) = Lease::pair()?;
    let reply: ReservationReply = exchange(
        &Request::ReserveMountAttempt {
            service: service.into(),
        },
        Some(&peer),
        clock,
    )?;
    reply.attempt.validate()?;
    if reply.snapshot.service != service || reply.attempt.service != service {
        return Err("The connection service changed. Try connecting again.".into());
    }
    Ok((reply, lease))
}

/// Each header/body read shares one absolute budget; descriptor ownership is
/// collected before JSON parsing and dropped on every rejection.
pub fn read_frame<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
) -> Result<(T, Option<std::os::fd::OwnedFd>), String> {
    read_frame_with_budget(stream, &mut || Duration::MAX)
}
pub fn read_frame_bounded<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    timeout: Duration,
    clock: &impl FrameClock,
) -> Result<(T, Option<std::os::fd::OwnedFd>), String> {
    read_frame_with_budget(stream, &mut frame_budget(clock, timeout))
}

fn frame_budget(clock: &impl FrameClock, timeout: Duration) -> impl FnMut() -> Duration + '_ {
    let end = clock.deadline(timeout);
    move || clock.remaining(end)
}
fn wait_io(
    stream: &UnixStream,
    interest: seeddesk_wait::Interest,
    budget: &mut impl FnMut() -> Duration,
) -> Result<(), String> {
    let first = budget();
    if first.is_zero() {
        return Err("The connection did not answer in time.".into());
    }
    let first = std::cell::Cell::new(Some(first));
    let budget = std::cell::RefCell::new(budget);
    let bound = || {
        let left = first.take().unwrap_or_else(|| budget.borrow_mut()());
        (!left.is_zero()).then_some(left)
    };
    if seeddesk_wait::ready(stream, interest, &bound)
        .map_err(|_| "The connection could not be observed.")?
    {
        Ok(())
    } else {
        Err("The connection did not answer in time.".into())
    }
}
fn receive(
    stream: &UnixStream,
    bytes: &mut [u8],
    descriptors: &mut Vec<std::os::fd::OwnedFd>,
    budget: &mut impl FnMut() -> Duration,
) -> Result<usize, String> {
    use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
    loop {
        wait_io(stream, seeddesk_wait::Interest::Readable, budget)?;
        let mut control = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(32))];
        let mut control = RecvAncillaryBuffer::new(&mut control);
        let result = recvmsg(
            stream,
            &mut [std::io::IoSliceMut::new(bytes)],
            &mut control,
            RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
        );
        let result = match result {
            Ok(result) => result,
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
            Err(_) => return Err("The connection message could not be received.".into()),
        };
        for ancillary in control.drain() {
            match ancillary {
                RecvAncillaryMessage::ScmRights(fds) => descriptors.extend(fds),
                _ => return Err("The connection sent an unexpected capability.".into()),
            }
        }
        if result.flags.contains(ReturnFlags::CTRUNC) || descriptors.len() > 1 {
            return Err("The connection sent too many file capabilities.".into());
        }
        if result.bytes == 0 {
            return Err("The connection ended during its message.".into());
        }
        return Ok(result.bytes);
    }
}
fn receive_all(
    stream: &UnixStream,
    mut bytes: &mut [u8],
    fds: &mut Vec<std::os::fd::OwnedFd>,
    budget: &mut impl FnMut() -> Duration,
) -> Result<(), String> {
    while !bytes.is_empty() {
        let n = receive(stream, bytes, fds, budget)?;
        bytes = &mut bytes[n..];
    }
    Ok(())
}
pub(super) fn read_frame_with_budget<T: serde::de::DeserializeOwned>(
    stream: &UnixStream,
    budget: &mut impl FnMut() -> Duration,
) -> Result<(T, Option<std::os::fd::OwnedFd>), String> {
    let mut size = [0; 4];
    let mut descriptors = Vec::new();
    receive_all(stream, &mut size, &mut descriptors, budget)?;
    let len = u32::from_le_bytes(size) as usize;
    if len > MAX_PACKET {
        return Err("The connection message is too large.".into());
    }
    let mut body = vec![0; len];
    receive_all(stream, &mut body, &mut descriptors, budget)?;
    let value = serde_json::from_slice(&body)
        .map_err(|_| "The connection message could not be read.".to_owned())?;
    Ok((value, descriptors.pop()))
}
pub fn write_frame<T: Serialize>(
    stream: &mut UnixStream,
    value: &T,
    fd: Option<&std::os::fd::OwnedFd>,
    clock: &impl FrameClock,
) -> Result<(), String> {
    write_frame_with_budget(
        stream,
        value,
        fd,
        &mut frame_budget(clock, Duration::from_secs(5)),
    )
}
pub(super) fn write_frame_with_budget<T: Serialize>(
    stream: &UnixStream,
    value: &T,
    fd: Option<&std::os::fd::OwnedFd>,
    budget: &mut impl FnMut() -> Duration,
) -> Result<(), String> {
    use rustix::net::{send, sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let body = serde_json::to_vec(value)
        .map_err(|_| "The connection message could not be written.".to_owned())?;
    if body.len() > MAX_PACKET {
        return Err("The connection message is too large.".into());
    }
    let header = (body.len() as u32).to_le_bytes();
    let fds = fd.map(|f| f.as_fd()).into_iter().collect::<Vec<_>>();
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err("The file capability could not be sent.".into());
    }
    let sent = loop {
        wait_io(stream, seeddesk_wait::Interest::Writable, budget)?;
        match sendmsg(
            stream,
            &[std::io::IoSlice::new(&header)],
            &mut control,
            SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
        ) {
            Ok(n) if n > 0 => break n,
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
            _ => return Err("The connection message could not be sent.".into()),
        }
    };
    for part in [&header[sent..], &body[..]] {
        let mut remaining = part;
        while !remaining.is_empty() {
            wait_io(stream, seeddesk_wait::Interest::Writable, budget)?;
            match send(stream, remaining, SendFlags::DONTWAIT | SendFlags::NOSIGNAL) {
                Ok(n) if n > 0 => remaining = &remaining[n..],
                Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
                _ => return Err("The connection message could not be sent.".into()),
            }
        }
    }
    Ok(())
}
/// Import is authorized relative to this directory, never a sender pathname.
pub fn call_with_directory(
    request: &Request,
    directory: &std::fs::File,
    clock: &impl FrameClock,
) -> Result<Reply, String> {
    let fd = directory.try_clone().map_err(|e| e.to_string())?.into();
    exchange(request, Some(&fd), clock)
}
/// A `Change` on a connected source. The reply waits for the backend, whose
/// own stall bound in the service ends a backend that stops answering.
pub fn change(request: &Request, clock: &impl FrameClock) -> Result<ChangeReply, String> {
    if !matches!(request, Request::Change { .. }) {
        return Err("That request is not a change.".into());
    }
    exchange_waiting(request, None, true, clock)
}
/// Takes ownership of source to close sender's copy after send, avoiding pipe deadlocks if the
/// service stops reading.
pub fn write(
    request: &Request,
    source: std::os::fd::OwnedFd,
    clock: &impl FrameClock,
) -> Result<ChangeReply, String> {
    if !matches!(request, Request::Write { .. }) {
        return Err("That request is not a write.".into());
    }
    request.validate()?;
    let mut budget = frame_budget(clock, Duration::from_secs(40));
    let stream = connect().map_err(|e| e.to_string())?;
    let sent = write_frame_with_budget(&stream, request, Some(&source), &mut budget);
    drop(source);
    let result = sent.and_then(|()| {
        let (reply, fd) = read_frame_with_budget(&stream, &mut || Duration::MAX)?;
        if fd.is_some() {
            return Err("The connection reply sent an unexpected file capability.".into());
        }
        Ok(reply)
    });
    let _ = stream.shutdown(std::net::Shutdown::Both);
    result
}
fn exchange<T: serde::de::DeserializeOwned>(
    request: &Request,
    descriptor: Option<&std::os::fd::OwnedFd>,
    clock: &impl FrameClock,
) -> Result<T, String> {
    exchange_waiting(request, descriptor, false, clock)
}
fn exchange_waiting<T: serde::de::DeserializeOwned>(
    request: &Request,
    descriptor: Option<&std::os::fd::OwnedFd>,
    backend_paced: bool,
    clock: &impl FrameClock,
) -> Result<T, String> {
    request.validate()?;
    let mut budget = frame_budget(clock, Duration::from_secs(40));
    let stream = connect().map_err(|e| e.to_string())?;
    let result =
        write_frame_with_budget(&stream, request, descriptor, &mut budget).and_then(|()| {
            // A backend-paced answer arrives when the remote work ends, which
            // depends on its size; only the request framing is bounded here.
            let (reply, fd) = if backend_paced {
                read_frame_with_budget(&stream, &mut || Duration::MAX)?
            } else {
                read_frame_with_budget(&stream, &mut budget)?
            };
            if fd.is_some() {
                return Err("The connection reply sent an unexpected file capability.".into());
            }
            Ok(reply)
        });
    let _ = stream.shutdown(std::net::Shutdown::Both);
    result
}

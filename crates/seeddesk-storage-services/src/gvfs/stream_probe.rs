//! A capability probe closes the actual backend handle before claiming success.
use super::native::Native;
use super::*;
use crate::dbus::Value;
use seeddesk_wait::Bound;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
};
pub fn send(stream: &mut UnixStream, request: &[u8], bound: &impl Bound) -> std::io::Result<()> {
    stream.set_nonblocking(true)?;
    let mut sent = 0;
    while sent < request.len() {
        if bound.remaining().is_none() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        match stream.write(&request[sent..]) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => sent += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if !seeddesk_wait::ready(&*stream, seeddesk_wait::Interest::Writable, bound)? {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
pub fn receive(
    stream: &mut UnixStream,
    reply: &mut [u8],
    bound: &impl Bound,
) -> std::io::Result<()> {
    stream.set_nonblocking(true)?;
    let mut read = 0;
    while read < reply.len() {
        if bound.remaining().is_none() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        match stream.read(&mut reply[read..]) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => read += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if !seeddesk_wait::ready(&*stream, seeddesk_wait::Interest::Readable, bound)? {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
pub fn close(stream: &mut UnixStream, bound: &impl Bound) -> std::io::Result<()> {
    let request = [2u32, 1, 0, 0, 0]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect::<Vec<_>>();
    send(stream, &request, bound)?;
    let mut reply = [0u8; 16];
    receive(stream, &mut reply, bound)?;
    let words = reply
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_be_bytes(*b))
        .collect::<Vec<_>>();
    let closed = [4, 1, 0, 0]; // theme-ratchet: content; GVfs CLOSED packet.
    if words != closed {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(())
}
pub fn probe(
    native: &Native,
    lease: lease_registry::Lease,
    bound: Arc<seeddesk_core::clock::Until>,
) -> Option<bool> {
    let response = native
        .endpoint
        .call(
            lease.clone(),
            "OpenForRead",
            vec![
                tracker_protocol::byte_string(&lease.base),
                Value::Uint32(std::process::id()),
            ],
            endpoint::Kind::Open,
            None,
            Arc::clone(&bound),
        )
        .ok()?;
    if let Err(failure) = native.api.check_reply(&response.message) {
        return (failure.kind == FailureKind::Unsupported).then_some(false);
    }
    finish(&response.message, &*bound)
}
pub fn take(message: &crate::dbus::Message) -> Option<UnixStream> {
    if message.unix_fd_count() != 1
        || !matches!(
            message.body.as_slice(),
            [Value::UnixFd(0), Value::Bool(_)]
                | [Value::UnixFd(0), Value::Bool(_), Value::Uint64(_)]
        )
    {
        return None;
    }
    // Operations validated sender, serial, generation, exact body and complete
    // ancillary count before this is allowed to duplicate/adopt the descriptor.
    let fd = message.unix_fd(0).ok()?;
    let stream = UnixStream::from(fd);
    let mut socket_type: libc::c_int = 0;
    let mut length = std::mem::size_of_val(&socket_type) as libc::socklen_t;
    // SAFETY: getsockopt writes only the supplied live fixed-size socket-type buffer.
    let valid = unsafe {
        libc::getsockopt(
            std::os::fd::AsRawFd::as_raw_fd(&stream),
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut socket_type).cast(),
            &raw mut length,
        ) == 0
    };
    if !valid || socket_type != libc::SOCK_STREAM || stream.peer_addr().is_err() {
        seeddesk_core::socket_end::end_socket(&stream);
        return None;
    }
    Some(stream)
}
pub fn finish(message: &crate::dbus::Message, bound: &impl Bound) -> Option<bool> {
    let mut stream = take(message)?;
    let result = close(&mut stream, bound);
    seeddesk_core::socket_end::end_socket(&stream);
    result.ok().map(|()| true)
}
#[cfg(test)]
#[path = "test_stream_probe.rs"]
mod tests;

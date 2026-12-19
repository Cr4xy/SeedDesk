//! Native changes and writes on the exact authenticated mount endpoint. No
//! FUSE path participates: every result is the backend's own, including the
//! close that a WebDAV backend turns into its upload. Protocol reference (no
//! copied source): https://github.com/GNOME/gvfs/blob/1.54.4/common/gvfsdaemonprotocol.h
//! and https://github.com/GNOME/gvfs/blob/1.54.4/common/org.gtk.vfs.xml
use super::native::Native;
use super::*;
use crate::dbus::Value;
use seeddesk_wait::Bound;
use std::{
    io::Read,
    os::{fd::OwnedFd, unix::net::UnixStream},
};
use tracker_protocol::byte_string;

/// GVfs caps write requests at 4 MiB; 1 MiB bounds stall evidence.
const CHUNK: usize = 1024 * 1024;
/// A backend that takes longer than this to accept one chunk, or a source
/// that delivers nothing for this long, has stalled. Neither judges size.
const STALL_SECONDS: u64 = 120;
const WRITE: u32 = 1;
const CLOSE: u32 = 2;
const REPLY_ERROR: u32 = 1;
const REPLY_WRITTEN: u32 = 3;
const REPLY_CLOSED: u32 = 4;
// GFileCopyFlags.
const COPY_OVERWRITE: u32 = 1;
const COPY_NOFOLLOW_SYMLINKS: u32 = 1 << 2;
const COPY_NO_FALLBACK_FOR_MOVE: u32 = 1 << 4;
const OPEN_FOR_WRITE_CREATE: u16 = 0;

pub fn change(native: &Arc<Native>, object: ObjectRef, change: Change) -> Option<Failure> {
    (|| -> Result<(), Failure> {
        let lease = native.file(&object)?;
        let bound = endpoint::bound("gvfs.native_change", STALL_SECONDS);
        let (member, body) = match &change {
            Change::MakeDirectory => ("MakeDirectory", vec![byte_string(&lease.base)]),
            Change::Delete => ("Delete", vec![byte_string(&lease.base)]),
            Change::Move { to, replace } => {
                let destination = native.file(&ObjectRef {
                    mount: object.mount.clone(),
                    relative_path: to.clone(),
                })?;
                let mut flags = COPY_NOFOLLOW_SYMLINKS | COPY_NO_FALLBACK_FOR_MOVE;
                if *replace {
                    flags |= COPY_OVERWRITE;
                }
                (
                    "Move",
                    vec![
                        byte_string(&lease.base),
                        byte_string(&destination.base),
                        Value::Uint32(flags),
                        // GVfs's own marker for a move without progress callbacks.
                        Value::ObjectPath("/org/gtk/vfs/void".into()),
                    ],
                )
            }
        };
        let response =
            native
                .endpoint
                .call(lease, member, body, endpoint::Kind::Simple, None, bound)?;
        native.api.check_reply(&response.message)
    })()
    .err()
}

pub fn write(
    native: &Arc<Native>,
    object: ObjectRef,
    length: u64,
    source: Option<OwnedFd>,
) -> Option<Failure> {
    let result = (|| -> Result<(), Failure> {
        let source = std::fs::File::from(source.ok_or_else(|| {
            Failure::new(
                FailureKind::Permission,
                "The data for this file did not arrive.",
            )
        })?);
        // Waiting for the caller's data observes the stall bound below.
        let flags = rustix::fs::fcntl_getfl(&source).map_err(|e| staging::local_error(e.into()))?;
        rustix::fs::fcntl_setfl(&source, flags | rustix::fs::OFlags::NONBLOCK)
            .map_err(|e| staging::local_error(e.into()))?;
        let lease = native.file(&object)?;
        let response = native.endpoint.call(
            lease.clone(),
            "OpenForWrite",
            vec![
                byte_string(&lease.base),
                Value::Uint16(OPEN_FOR_WRITE_CREATE),
                Value::Str(String::new()),
                Value::Bool(false),
                Value::Uint32(0),
                Value::Uint32(std::process::id()),
            ],
            endpoint::Kind::Open,
            None,
            endpoint::bound("gvfs.native_write_open", STALL_SECONDS),
        )?;
        native.api.check_reply(&response.message)?;
        let mut stream = stream_probe::take(&response.message).ok_or_else(invalid)?;
        let mut serial = 1;
        let copied = copy(&mut stream, &mut Source(source), length, &mut serial);
        // Closing commits on every backend, so a refused copy closes too and
        // then removes the object it created; it never claims the close.
        let closed = close(&mut stream, serial);
        seeddesk_core::socket_end::end_socket(&stream);
        match (copied, closed) {
            (Ok(()), closed) => closed,
            (Err(failure), _) => Err(remove_created(native, &object, failure)),
        }
    })();
    result.err()
}

/// A write that was refused after the backend created the object removes it,
/// because this request created it: CREATE mode never opens an existing one.
fn remove_created(native: &Arc<Native>, object: &ObjectRef, failure: Failure) -> Failure {
    match change(native, object.clone(), Change::Delete) {
        None => failure,
        Some(_) => Failure {
            message: format!(
                "{} The unfinished file could not be removed and is still on the share.",
                failure.message
            ),
            ..failure
        },
    }
}

fn invalid() -> Failure {
    Failure::new(
        FailureKind::Io,
        "The share's file stream ended without confirming the written data.",
    )
}

fn source_ended() -> Failure {
    Failure::new(
        FailureKind::Cancelled,
        "The file was not written completely because its data stopped arriving.",
    )
}

trait Input {
    fn read(&mut self, buffer: &mut [u8], bound: &impl Bound) -> Result<usize, Failure>;
}
struct Source(std::fs::File);
impl Input for Source {
    fn read(&mut self, buffer: &mut [u8], bound: &impl Bound) -> Result<usize, Failure> {
        loop {
            match self.0.read(buffer) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if !seeddesk_wait::ready(&self.0, seeddesk_wait::Interest::Readable, bound)
                        .map_err(staging::local_error)?
                    {
                        return Err(source_ended());
                    }
                }
                Err(e) => return Err(staging::local_error(e)),
            }
        }
    }
}

fn words(bytes: &[u8; 16]) -> [u32; 4] {
    std::array::from_fn(|i| u32::from_be_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
}

fn request(command: u32, serial: u32, data: &[u8]) -> Vec<u8> {
    let mut bytes = [command, serial, 0, 0, data.len() as u32]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect::<Vec<_>>();
    bytes.extend_from_slice(data);
    bytes
}

fn send(stream: &mut UnixStream, bytes: &[u8], bound: &impl Bound) -> Result<(), Failure> {
    stream_probe::send(stream, bytes, bound).map_err(|_| invalid())
}

fn reply(stream: &mut UnixStream, serial: u32, bound: &impl Bound) -> Result<[u32; 4], Failure> {
    let mut header = [0; 16];
    stream_probe::receive(stream, &mut header, bound).map_err(|_| invalid())?;
    let reply = words(&header);
    if reply[1] != serial {
        return Err(invalid());
    }
    if reply[0] == REPLY_ERROR {
        return Err(native_error(stream, reply[2], reply[3], bound));
    }
    Ok(reply)
}

/// An error reply carries the GError domain and message after the header.
/// Only its domain and code leave this process; the backend's text never does.
fn native_error(stream: &mut UnixStream, code: u32, length: u32, bound: &impl Bound) -> Failure {
    if length == 0 || length > 64 * 1024 || code > i32::MAX as u32 {
        return invalid();
    }
    let mut bytes = vec![0; length as usize];
    if stream_probe::receive(stream, &mut bytes, bound).is_err() {
        return invalid();
    }
    let strings = bytes.split(|b| *b == 0).collect::<Vec<_>>();
    if strings.len() != 3
        || !strings[2].is_empty()
        || strings[0].is_empty()
        || strings[0].len() > 128
        || !strings[0].iter().all(u8::is_ascii_graphic)
    {
        return invalid();
    }
    let domain = String::from_utf8_lossy(strings[0]).into_owned();
    let mut failure = Failure::new(
        if domain == "g-io-error-quark" && code == 19 {
            FailureKind::Cancelled
        } else {
            FailureKind::Io
        },
        "The share refused the written data.",
    );
    failure.native = Some(NativeFailure {
        domain,
        code: code as i32,
    });
    failure
}

/// Sends exactly `length` source bytes and requires the source to end there.
fn copy(
    stream: &mut UnixStream,
    source: &mut impl Input,
    length: u64,
    serial: &mut u32,
) -> Result<(), Failure> {
    let mut sent = 0u64;
    let mut buffer = vec![0; CHUNK];
    loop {
        let bound = endpoint::bound("gvfs.native_write", STALL_SECONDS);
        let wanted = usize::try_from((length - sent).min(CHUNK as u64)).unwrap_or(CHUNK);
        // One byte beyond the promised length proves the source ends there.
        let probe = if wanted == 0 { 1 } else { wanted };
        let mut filled = 0;
        while filled < probe {
            let n = source.read(&mut buffer[filled..probe], &*bound)?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if wanted == 0 {
            return if filled == 0 {
                Ok(())
            } else {
                Err(Failure::new(
                    FailureKind::Io,
                    "The file changed size while it was being written.",
                ))
            };
        }
        if filled < wanted {
            return Err(source_ended());
        }
        let mut offset = 0;
        while offset < filled {
            send(
                stream,
                &request(WRITE, *serial, &buffer[offset..filled]),
                &*bound,
            )?;
            let written = reply(stream, *serial, &*bound)?;
            *serial = serial.checked_add(1).ok_or_else(invalid)?;
            if written[0] != REPLY_WRITTEN
                || written[2] == 0
                || written[2] as usize > filled - offset
            {
                return Err(invalid());
            }
            offset += written[2] as usize;
        }
        sent += filled as u64;
    }
}

/// Close is the commit: its reply, not the earlier writes, says the file exists.
fn close(stream: &mut UnixStream, serial: u32) -> Result<(), Failure> {
    let bound = endpoint::bound("gvfs.native_write_close", STALL_SECONDS);
    send(stream, &request(CLOSE, serial, &[]), &*bound)?;
    let closed = reply(stream, serial, &*bound)?;
    if closed[0] != REPLY_CLOSED || closed[2] != 0 || closed[3] > 4096 {
        return Err(invalid());
    }
    // The entity tag is not needed; read it so the stream ends cleanly.
    let mut etag = vec![0; closed[3] as usize];
    stream_probe::receive(stream, &mut etag, &*bound).map_err(|_| invalid())?;
    Ok(())
}

#[cfg(test)]
#[path = "test_native_change.rs"]
mod tests;

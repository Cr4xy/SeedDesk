//! Complete reads on a descriptor from the exact authenticated mount endpoint.
//! The GVfs read-channel framing is shared by SMB and DAV; no URI re-resolution
//! or projected POSIX path participates. Protocol reference (no copied source):
//! https://github.com/GNOME/gvfs/blob/1.54.4/common/gvfsdaemonprotocol.h
use super::*;
use crate::dbus::Value;
use std::{
    ffi::CStr,
    fs::OpenOptions,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt, net::UnixStream},
};
const BUFFER: usize = 64 * 1024;
const MAX_PACKET: u32 = 256 * 1024; // GVfs read-channel maximum, including read-ahead.
#[derive(Default)]
pub struct Streams(Mutex<BTreeMap<Handle, UnixStream>>);
struct Stream<'a> {
    stream: UnixStream,
    registry: Option<&'a Streams>,
    handle: Handle,
}
impl Streams {
    fn register<'a>(
        &'a self,
        cancelled_handles: &Mutex<std::collections::BTreeSet<Handle>>,
        handle: &Handle,
        stream: UnixStream,
    ) -> Result<Stream<'a>, Failure> {
        let mut retained = Stream {
            stream,
            registry: None,
            handle: handle.clone(),
        };
        let socket = retained.stream.try_clone().map_err(staging::local_error)?;
        // Cancel publishes intent under this same guard before ending an
        // installed socket. Registration therefore cannot miss either order.
        let cancelled_handles = cancelled_handles.lock().unwrap();
        if cancelled_handles.contains(handle) {
            return Err(cancelled());
        }
        let mut streams = self.0.lock().unwrap();
        if streams.contains_key(handle) {
            return Err(Failure::new(
                FailureKind::Busy,
                "This import already has a native file stream.",
            ));
        }
        streams.insert(handle.clone(), socket);
        retained.registry = Some(self);
        Ok(retained)
    }
    pub fn cancel(&self, handle: &Handle) {
        if let Some(stream) = self.0.lock().unwrap().get(handle) {
            seeddesk_core::socket_end::end_socket(stream);
        }
    }
}
impl Drop for Stream<'_> {
    fn drop(&mut self) {
        seeddesk_core::socket_end::end_socket(&self.stream);
        if let Some(registry) = self.registry {
            registry.0.lock().unwrap().remove(&self.handle);
        }
    }
}
trait Channel {
    fn send(&mut self, bytes: &[u8]) -> Result<(), Failure>;
    fn receive(&mut self, bytes: &mut [u8]) -> Result<(), Failure>;
}
struct Socket<'a> {
    stream: Stream<'a>,
    bound: &'a seeddesk_core::clock::Until,
    cancelled: &'a Mutex<std::collections::BTreeSet<Handle>>,
}
impl Socket<'_> {
    fn error(&self, error: std::io::Error) -> Failure {
        if matches!(
            error.kind(),
            std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::NotConnected
        ) && self.cancelled.lock().unwrap().contains(&self.stream.handle)
        {
            cancelled()
        } else {
            staging::local_error(error)
        }
    }
}
impl Channel for Socket<'_> {
    fn send(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        stream_probe::send(&mut self.stream.stream, bytes, self.bound).map_err(|e| self.error(e))
    }
    fn receive(&mut self, bytes: &mut [u8]) -> Result<(), Failure> {
        stream_probe::receive(&mut self.stream.stream, bytes, self.bound).map_err(|e| self.error(e))
    }
}
fn invalid() -> Failure {
    Failure::new(
        FailureKind::Io,
        "The native file stream ended without confirmed complete data and close.",
    )
}
fn cancelled() -> Failure {
    Failure::new(
        FailureKind::Cancelled,
        "The import was cancelled; partial local output was kept.",
    )
}
fn request(
    channel: &mut impl Channel,
    command: u32,
    serial: u32,
    size: u32,
) -> Result<(), Failure> {
    channel.send(
        &[command, serial, size, 0, 0]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>(),
    )
}
fn header(channel: &mut impl Channel) -> Result<[u32; 4], Failure> {
    let mut bytes = [0; 16];
    channel.receive(&mut bytes)?;
    Ok(std::array::from_fn(|i| {
        u32::from_be_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}
fn native_error(channel: &mut impl Channel, code: u32, length: u32) -> Failure {
    if length == 0 || length > BUFFER as u32 || code > i32::MAX as u32 {
        return invalid();
    }
    let mut bytes = vec![0; length as usize];
    if let Err(f) = channel.receive(&mut bytes) {
        return f;
    }
    let strings = bytes.split(|b| *b == 0).collect::<Vec<_>>();
    if strings.len() != 3
        || !strings[2].is_empty()
        || strings[0].is_empty()
        || strings[0].len() > 128
        || !strings[0].iter().all(u8::is_ascii_graphic)
        || std::str::from_utf8(strings[1]).is_err()
    {
        return invalid();
    }
    let domain = std::str::from_utf8(strings[0]).unwrap().to_owned();
    let mut failure = Failure::new(
        if domain == "g-io-error-quark" && code == 19 {
            FailureKind::Cancelled
        } else {
            FailureKind::Io
        },
        "The native file read or close failed.",
    );
    failure.native = Some(NativeFailure {
        domain,
        code: code as i32,
    });
    failure
}
fn copy(
    channel: &mut impl Channel,
    sink: &mut impl Write,
    expected: Option<u64>,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<u64, Failure> {
    let mut serial = 1u32;
    let mut total = 0u64;
    let mut ahead = false;
    let mut eof = false;
    let mut buffer = [0; BUFFER];
    while !eof {
        if is_cancelled() {
            return Err(cancelled());
        }
        request(channel, 0, serial, BUFFER as u32)?;
        loop {
            if is_cancelled() {
                return Err(cancelled());
            }
            let [kind, sequence, size, generation] = header(channel)?;
            let speculative = sequence == 0 && serial >= 3 && !ahead;
            if sequence != serial && !speculative {
                return Err(invalid());
            }
            if kind == 1 {
                return Err(native_error(channel, size, generation));
            }
            if kind != 0 || generation != 0 || size > MAX_PACKET || (eof && size != 0) {
                return Err(invalid());
            }
            if speculative {
                ahead = true;
            }
            let next = total.checked_add(u64::from(size)).ok_or_else(invalid)?;
            if expected.is_some_and(|limit| next > limit) {
                return Err(invalid());
            }
            let mut remaining = size as usize;
            while remaining > 0 {
                if is_cancelled() {
                    return Err(cancelled());
                }
                let count = remaining.min(buffer.len());
                channel.receive(&mut buffer[..count])?;
                sink.write_all(&buffer[..count])
                    .map_err(staging::local_error)?;
                remaining -= count;
            }
            total = next;
            eof |= size == 0;
            if sequence == serial {
                break;
            }
        }
        serial = serial.checked_add(1).ok_or_else(invalid)?;
    }
    if expected.is_some_and(|length| length != total) {
        return Err(invalid());
    }
    if is_cancelled() {
        return Err(cancelled());
    }
    request(channel, 2, serial, 0)?;
    let reply = header(channel)?;
    if reply[0] == 1 && reply[1] == serial {
        return Err(native_error(channel, reply[2], reply[3]));
    }
    if reply != [4, serial, 0, 0] {
        return Err(invalid());
    }
    Ok(total)
}
pub fn pull(
    native: &native::Native,
    source: lease_registry::Lease,
    handle: &Handle,
    destination: &CStr,
    expected: Option<u64>,
    bound: Arc<seeddesk_core::clock::Until>,
) -> Result<Option<u64>, Failure> {
    // Open admission uses the caller's existing cumulative native-pull bound.
    let response = native.endpoint.call(
        source.clone(),
        "OpenForRead",
        vec![
            tracker_protocol::byte_string(&source.base),
            Value::Uint32(std::process::id()),
        ],
        endpoint::Kind::Open,
        Some(handle.clone()),
        Arc::clone(&bound),
    )?;
    native.api.check_reply(&response.message)?;
    let stream = native.streams.register(
        &native.cancelled,
        handle,
        stream_probe::take(&response.message).ok_or_else(invalid)?,
    )?;
    let mut channel = Socket {
        stream,
        bound: &bound,
        cancelled: &native.cancelled,
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(std::ffi::OsStr::from_bytes(destination.to_bytes()))
        .map_err(staging::local_error)?;
    let total = copy(&mut channel, &mut file, expected, || {
        native.cancelled.lock().unwrap().contains(handle)
    })?;
    Ok(Some(total))
}
#[cfg(test)]
#[path = "test_native_stream.rs"]
mod tests;

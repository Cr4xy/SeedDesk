//! Version one, bounded binary framing. Payload strings are opaque bytes.
use super::sys;
use std::{
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::net::UnixStream,
};
pub const MAX_BODY: usize = 256 * 1024;
pub const MAX_FDS: usize = 64;
pub const MAGIC: &[u8; 4] = b"SDL1";
pub const PREPARE_SESSION: u8 = 10;
pub const PREPARE_LAUNCH: u8 = 11;
pub const BIND: u8 = 12;
pub const SEAL_X11: u8 = 13;
pub const END_SESSION: u8 = 20;
pub const ADOPT_BROKER: u8 = 21;
pub const CAPABILITIES: u8 = 22;
pub const LOGIN_RECORD_WRITER: u32 = 1;
pub const ACCOUNT_LOGIN: u32 = 2;
pub const BROKER_BUSY: u32 = 4;
/// The running executable carries the fixed display-manager adoption route.
pub const DISPLAY_MANAGER_ADOPTION: u32 = 8;
pub const OPENED_LOGIN: u8 = 23;
/// Login contract 2 (leader leaves scope, broker group protected); same frame layout as
/// OPENED_LOGIN.
pub const OPENED_LOGIN_V2: u8 = 31;
pub const RESTART_BROKER: u8 = 24;
pub const ACCOUNT_BROKER_STATE: u8 = 25;
pub const BROKER_READY: u8 = 26;
pub const ACCOUNT_LOGIN_FACTS: u8 = 27;
pub const BROKER_EXIT_REPORT: u8 = 28;
pub const BROKER_WATCHDOG_FAILED: u8 = 29;
pub const SPAWN: u8 = 14;
/// Opt-in guardian-owned descendant custody. Unknown operations are refused
/// before birth by older installed components; ordinary SPAWN is unchanged.
pub const SPAWN_TREE: u8 = 30;
pub const TREE_RETIRED_V1: &[u8] = b"tree-retired-v1";
pub const STATUS: u8 = 15;
pub const MOUNT_FUSE: u8 = 16;
pub const UNMOUNT: u8 = 17;
pub const LEND_SOCKET: u8 = 18;
pub const RELEASE: u8 = 19;

/// Explicit opt-in for a short private runtime and declared endpoint mounts.
/// An older installed spawner refuses these bytes before creating a launch.
pub const LAUNCH_COOPERATION_VERSION: u8 = 1;
pub const MAX_COOPERATION_ENDPOINTS: usize = 32;

pub fn validate_cooperation_endpoints(endpoints: &[String]) -> io::Result<()> {
    if endpoints.len() > MAX_COOPERATION_ENDPOINTS {
        return Err(invalid("too many application cooperation endpoints"));
    }
    let mut names = std::collections::BTreeSet::new();
    for path in endpoints {
        let Some(name) = path.strip_prefix("app/") else {
            return Err(invalid(
                "application cooperation endpoint must lie below app/",
            ));
        };
        if path.len() > 64
            || name.is_empty()
            || matches!(name, "." | "..")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || !names.insert(path)
        {
            return Err(invalid(
                "invalid or repeated application cooperation endpoint",
            ));
        }
    }
    Ok(())
}

/// Legacy empty requests stay valid; new clients always opt in even with no endpoints for the short
/// alias.
pub fn launch_cooperation_request(reader: &mut Reader<'_>) -> io::Result<Vec<String>> {
    if reader.0.is_empty() {
        return Ok(Vec::new());
    }
    if reader.byte()? != LAUNCH_COOPERATION_VERSION {
        return Err(invalid(
            "unsupported application cooperation launch version",
        ));
    }
    let count = reader.u32()? as usize;
    if count > MAX_COOPERATION_ENDPOINTS {
        return Err(invalid("too many application cooperation endpoints"));
    }
    let mut endpoints = Vec::with_capacity(count);
    for _ in 0..count {
        endpoints.push(
            std::str::from_utf8(reader.bytes()?)
                .map_err(|_| invalid("application cooperation endpoint is not UTF-8"))?
                .to_owned(),
        );
    }
    reader.finish()?;
    validate_cooperation_endpoints(&endpoints)?;
    Ok(endpoints)
}

pub fn write_launch_cooperation(writer: &mut Writer, endpoints: &[String]) -> io::Result<()> {
    validate_cooperation_endpoints(endpoints)?;
    writer.byte(LAUNCH_COOPERATION_VERSION);
    writer.u32(endpoints.len() as u32);
    for endpoint in endpoints {
        writer.bytes(endpoint.as_bytes());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn cooperation_launch_is_explicit_versioned_and_contains_only_endpoint_leaves() {
    assert!(launch_cooperation_request(&mut Reader(&[]))
        .unwrap()
        .is_empty());
    for endpoints in [Vec::new(), vec!["app/org.example.Native".to_owned()]] {
        let mut request = Writer::default();
        write_launch_cooperation(&mut request, &endpoints).unwrap();
        assert!(
            Reader(&request.0).finish().is_err(),
            "an old reader must refuse before launch mutation"
        );
        assert_eq!(
            launch_cooperation_request(&mut Reader(&request.0)).unwrap(),
            endpoints
        );
        request.byte(0);
        assert!(launch_cooperation_request(&mut Reader(&request.0)).is_err());
    }
    for endpoint in [
        "", "app", "app/..", "app/.", "/app/a", "app/a/b", "app//b", "bus", "app/a\\b",
    ] {
        assert!(
            validate_cooperation_endpoints(&[endpoint.to_owned()]).is_err(),
            "{endpoint}"
        );
    }
    assert!(validate_cooperation_endpoints(&["app/a".into(), "app/a".into()]).is_err());
    assert!(
        validate_cooperation_endpoints(&vec!["app/a".into(); MAX_COOPERATION_ENDPOINTS + 1])
            .is_err()
    );
    assert!(launch_cooperation_request(&mut Reader(&[2])).is_err());
}

/// Session preparation reply contents, by request mode.
pub const SESSION_DESCRIPTORS: u8 = 0;
/// Also the adopted scope.
pub const SESSION_SCOPE: u8 = 1;
/// Also the adopted scope and O_PATH handles of the machine `/tmp` and
/// `/tmp/.X11-unix`, which the session view hides.
pub const SESSION_MACHINE_DIRECTORIES: u8 = 2;

/// Empty v1 requests keep their original reply. Only an explicit opt-in
/// receives more; installed older brokers can keep parsing their mode.
pub fn session_request(reader: &mut Reader<'_>) -> io::Result<u8> {
    if reader.0.is_empty() {
        return Ok(SESSION_DESCRIPTORS);
    }
    let mode = reader.byte()?;
    if !matches!(mode, SESSION_SCOPE | SESSION_MACHINE_DIRECTORIES) {
        return Err(invalid("unsupported session preparation mode"));
    }
    reader.finish()?;
    Ok(mode)
}

#[cfg(test)]
#[test]
fn session_replies_grow_only_by_explicit_opt_in() {
    assert_eq!(
        session_request(&mut Reader(&[])).unwrap(),
        SESSION_DESCRIPTORS
    );
    assert_eq!(session_request(&mut Reader(&[1])).unwrap(), SESSION_SCOPE);
    assert_eq!(
        session_request(&mut Reader(&[2])).unwrap(),
        SESSION_MACHINE_DIRECTORIES
    );
    for body in [&[0][..], &[3][..], &[1, 0][..], &[2, 0][..]] {
        assert!(session_request(&mut Reader(body)).is_err());
    }
}

pub fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
const fn aligned(n: usize) -> usize {
    (n + std::mem::size_of::<usize>() - 1) & !(std::mem::size_of::<usize>() - 1)
}
pub fn peer(stream: &UnixStream) -> io::Result<sys::Credentials> {
    let mut value = sys::Credentials {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut size = std::mem::size_of_val(&value) as u32;
    sys::checked(unsafe {
        sys::getsockopt(
            stream.as_raw_fd(),
            sys::SOL_SOCKET,
            17,
            (&raw mut value).cast(),
            &raw mut size,
        )
    })?;
    if size as usize != std::mem::size_of_val(&value) {
        return Err(invalid("wrong peer credential size"));
    }
    Ok(value)
}
pub struct Packet {
    pub body: Vec<u8>,
    pub fds: Vec<OwnedFd>,
}

/// One version-one frame. Every poll performs bounded nonblocking work and
/// retains both partial bytes and received descriptors until completion.
#[derive(Default)]
pub struct Incoming {
    header: [u8; 4],
    header_read: usize,
    body: Vec<u8>,
    body_read: usize,
    fds: Vec<OwnedFd>,
}
impl Incoming {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn poll(&mut self, stream: &mut UnixStream) -> io::Result<Option<Packet>> {
        for _ in 0..16 {
            if self.header_read < 4 {
                let count = if self.header_read == 0 {
                    let mut control = [0usize; 36];
                    let mut vec = sys::Iovec {
                        base: self.header.as_mut_ptr().cast(),
                        len: 4,
                    };
                    let mut message = sys::MsgHdr {
                        name: std::ptr::null_mut(),
                        namelen: 0,
                        iov: &raw mut vec,
                        iovlen: 1,
                        control: control.as_mut_ptr().cast(),
                        controllen: std::mem::size_of_val(&control),
                        flags: 0,
                    };
                    let count = unsafe {
                        sys::recvmsg(
                            stream.as_raw_fd(),
                            &raw mut message,
                            sys::MSG_CMSG_CLOEXEC | 0x40,
                        )
                    };
                    if count < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() == io::ErrorKind::WouldBlock {
                            return Ok(None);
                        }
                        if error.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(error);
                    }
                    self.fds = ancillary(&control, &message)?;
                    count as usize
                } else {
                    match stream.read(&mut self.header[self.header_read..]) {
                        Ok(count) => count,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    }
                };
                if count == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated spawner frame",
                    ));
                }
                self.header_read += count;
                if self.header_read < 4 {
                    continue;
                }
                let length = u32::from_le_bytes(self.header) as usize;
                if length > MAX_BODY {
                    return Err(invalid("oversized spawner payload"));
                }
                self.body.resize(length, 0);
            }
            if self.body_read == self.body.len() {
                let packet = Packet {
                    body: std::mem::take(&mut self.body),
                    fds: std::mem::take(&mut self.fds),
                };
                self.header_read = 0;
                self.body_read = 0;
                return Ok(Some(packet));
            }
            let end = self.body.len().min(self.body_read + 16 * 1024);
            match stream.read(&mut self.body[self.body_read..end]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated spawner frame",
                    ))
                }
                Ok(count) => self.body_read += count,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }
}
fn ancillary(control: &[usize], message: &sys::MsgHdr) -> io::Result<Vec<OwnedFd>> {
    let mut fds = Vec::new();
    let mut offset = 0;
    let mut malformed = message.controllen > std::mem::size_of_val(control);
    while offset + std::mem::size_of::<sys::CmsgHdr>() <= message.controllen
        && message.controllen <= std::mem::size_of_val(control)
    {
        let cmsg = unsafe {
            &*control
                .as_ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<sys::CmsgHdr>()
        };
        let head = aligned(std::mem::size_of::<sys::CmsgHdr>());
        if cmsg.len < head || cmsg.len > message.controllen - offset {
            malformed = true;
            break;
        }
        if cmsg.level == sys::SOL_SOCKET && cmsg.kind == sys::SCM_RIGHTS {
            let count = (cmsg.len - head) / std::mem::size_of::<RawFd>();
            for index in 0..count {
                let fd = unsafe {
                    *control
                        .as_ptr()
                        .cast::<u8>()
                        .add(offset + head)
                        .cast::<RawFd>()
                        .add(index)
                };
                fds.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            malformed |= !(cmsg.len - head).is_multiple_of(std::mem::size_of::<RawFd>());
        } else {
            malformed = true;
        }
        offset += aligned(cmsg.len);
    }
    if malformed || message.flags & sys::MSG_CTRUNC != 0 || fds.len() > MAX_FDS {
        return Err(invalid("invalid spawner descriptors"));
    }
    Ok(fds)
}

pub struct Outgoing {
    packet: Packet,
    header: [u8; 4],
    header_written: usize,
    body_written: usize,
}
impl Outgoing {
    pub fn new(packet: Packet) -> io::Result<Self> {
        if packet.body.len() > MAX_BODY || packet.fds.len() > MAX_FDS {
            return Err(invalid("oversized spawner message"));
        }
        Ok(Self {
            header: (packet.body.len() as u32).to_le_bytes(),
            packet,
            header_written: 0,
            body_written: 0,
        })
    }
    pub fn set_descriptors(&mut self, fds: Vec<OwnedFd>) -> io::Result<()> {
        if fds.len() > MAX_FDS || self.header_written != 0 {
            return Err(invalid("invalid outgoing descriptor replacement"));
        }
        self.packet.fds = fds;
        Ok(())
    }
    pub fn poll(&mut self, stream: &mut UnixStream) -> io::Result<bool> {
        for _ in 0..16 {
            if self.header_written < 4 {
                let count = if self.header_written == 0 {
                    let fds: Vec<_> = self.packet.fds.iter().map(AsRawFd::as_raw_fd).collect();
                    let mut vec = sys::Iovec {
                        base: self.header.as_ptr().cast_mut().cast(),
                        len: 4,
                    };
                    let mut control = [0usize; 36];
                    let mut message = sys::MsgHdr {
                        name: std::ptr::null_mut(),
                        namelen: 0,
                        iov: &raw mut vec,
                        iovlen: 1,
                        control: control.as_mut_ptr().cast(),
                        controllen: 0,
                        flags: 0,
                    };
                    if !fds.is_empty() {
                        let head = aligned(std::mem::size_of::<sys::CmsgHdr>());
                        let length = head + std::mem::size_of_val(fds.as_slice());
                        message.controllen = aligned(length);
                        unsafe {
                            let cmsg = message.control.cast::<sys::CmsgHdr>();
                            (*cmsg).len = length;
                            (*cmsg).level = sys::SOL_SOCKET;
                            (*cmsg).kind = sys::SCM_RIGHTS;
                            std::ptr::copy_nonoverlapping(
                                fds.as_ptr(),
                                message.control.cast::<u8>().add(head).cast(),
                                fds.len(),
                            );
                        }
                    }
                    let count = unsafe {
                        sys::sendmsg(
                            stream.as_raw_fd(),
                            &raw const message,
                            sys::MSG_NOSIGNAL | 0x40,
                        )
                    };
                    if count < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() == io::ErrorKind::WouldBlock {
                            return Ok(false);
                        }
                        if error.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(error);
                    }
                    count as usize
                } else {
                    match stream.write(&self.header[self.header_written..]) {
                        Ok(count) => count,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    }
                };
                if count == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "spawner header was not sent",
                    ));
                }
                self.header_written += count;
                if self.header_written < 4 {
                    continue;
                }
            }
            if self.body_written == self.packet.body.len() {
                return Ok(true);
            }
            let end = self.packet.body.len().min(self.body_written + 16 * 1024);
            match stream.write(&self.packet.body[self.body_written..end]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "spawner body was not sent",
                    ))
                }
                Ok(count) => self.body_written += count,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }
}
pub fn send(stream: &mut UnixStream, body: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if body.len() > MAX_BODY || fds.len() > MAX_FDS {
        return Err(invalid("oversized spawner message"));
    }
    send_raw(stream, &(body.len() as u32).to_le_bytes(), fds)?;
    stream.write_all(body)
}
/// Descriptor-bearing bytes for the fixed privileged compatibility protocol.
pub fn send_raw(stream: &mut UnixStream, bytes: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_BODY || fds.len() > MAX_FDS {
        return Err(invalid("oversized descriptor message"));
    }
    let mut vec = sys::Iovec {
        base: bytes.as_ptr().cast_mut().cast(),
        len: bytes.len(),
    };
    let mut control = [0usize; 36];
    let mut message = sys::MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &raw mut vec,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: 0,
        flags: 0,
    };
    if !fds.is_empty() {
        let length = aligned(std::mem::size_of::<sys::CmsgHdr>()) + std::mem::size_of_val(fds);
        message.controllen = aligned(length);
        unsafe {
            let cmsg = message.control.cast::<sys::CmsgHdr>();
            (*cmsg).len = length;
            (*cmsg).level = sys::SOL_SOCKET;
            (*cmsg).kind = sys::SCM_RIGHTS;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr(),
                message
                    .control
                    .cast::<u8>()
                    .add(aligned(std::mem::size_of::<sys::CmsgHdr>()))
                    .cast(),
                fds.len(),
            );
        }
    }
    let n = unsafe { sys::sendmsg(stream.as_raw_fd(), &raw const message, sys::MSG_NOSIGNAL) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n == 0 || n as usize > bytes.len() {
        return Err(invalid("spawner header was not sent"));
    }
    stream.write_all(&bytes[n as usize..])
}
pub fn receive(stream: &mut UnixStream) -> io::Result<Packet> {
    let deadline = stream
        .read_timeout()?
        .map(|timeout| sys::watchdog() + timeout);
    fn read_exact(
        stream: &mut UnixStream,
        mut bytes: &mut [u8],
        deadline: Option<std::time::Instant>,
    ) -> io::Result<()> {
        while !bytes.is_empty() {
            if let Some(deadline) = deadline {
                let remaining = deadline
                    .checked_duration_since(sys::watchdog())
                    .filter(|duration| !duration.is_zero())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::TimedOut, "spawner frame deadline expired")
                    })?;
                stream.set_read_timeout(Some(remaining))?;
            }
            match stream.read(bytes) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated spawner frame",
                    ))
                }
                Ok(n) => bytes = &mut bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    let mut header = [0u8; 4];
    let mut vec = sys::Iovec {
        base: header.as_mut_ptr().cast(),
        len: 4,
    };
    let mut control = [0usize; 36];
    let mut message = sys::MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &raw mut vec,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: std::mem::size_of_val(&control),
        flags: 0,
    };
    let n = unsafe { sys::recvmsg(stream.as_raw_fd(), &raw mut message, sys::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "spawner connection ended",
        ));
    }
    let fds = ancillary(&control, &message)?;
    read_exact(stream, &mut header[n as usize..], deadline)?;
    let length = u32::from_le_bytes(header) as usize;
    if length > MAX_BODY {
        return Err(invalid("oversized spawner payload"));
    }
    let mut body = vec![0; length];
    read_exact(stream, &mut body, deadline)?;
    Ok(Packet { body, fds })
}
#[derive(Default)]
pub struct Writer(pub Vec<u8>);
impl Writer {
    pub fn request(code: u8) -> Self {
        let mut w = Self(MAGIC.to_vec());
        w.byte(code);
        w
    }
    pub fn byte(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend(v.to_le_bytes());
    }
    pub fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend(v);
    }
}
pub struct Reader<'a>(pub &'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if n > self.0.len() {
            return Err(invalid("truncated spawner payload"));
        }
        let (value, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(value)
    }
    pub fn byte(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    pub fn finish(&self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(invalid("extra spawner fields"))
        }
    }
    pub fn operation(&mut self) -> io::Result<u8> {
        if self.take(4)? != MAGIC {
            return Err(invalid("unknown spawner protocol"));
        }
        self.byte()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_frames_do_not_hold_other_connections_and_descriptor_round_trips_remain_exact() {
        let (mut slow, mut server) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut input = Incoming::new();
        assert!(input.poll(&mut server).unwrap().is_none());
        slow.write_all(&[5, 0]).unwrap();
        assert!(input.poll(&mut server).unwrap().is_none());
        let (mut other, mut fast_server) = UnixStream::pair().unwrap();
        fast_server.set_nonblocking(true).unwrap();
        let fd = std::fs::File::open("/dev/null").unwrap();
        send(&mut other, b"ready", &[fd.as_raw_fd()]).unwrap();
        let packet = Incoming::new().poll(&mut fast_server).unwrap().unwrap();
        assert_eq!(packet.body, b"ready");
        assert_eq!(packet.fds.len(), 1);
        assert_eq!(
            sys::metadata(packet.fds[0].as_raw_fd()).unwrap().rdev(),
            sys::metadata(fd.as_raw_fd()).unwrap().rdev()
        );
        slow.write_all(&[0, 0, b'a']).unwrap();
        assert!(input.poll(&mut server).unwrap().is_none());
        slow.write_all(b"bcde").unwrap();
        assert_eq!(input.poll(&mut server).unwrap().unwrap().body, b"abcde");
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        reader.set_nonblocking(true).unwrap();
        let mut output = Outgoing::new(Packet {
            body: vec![42; MAX_BODY],
            fds: vec![fd.into()],
        })
        .unwrap();
        let mut receive = Incoming::new();
        let mut ended = false;
        let mut result = None;
        for _ in 0..1024 {
            ended |= output.poll(&mut writer).unwrap();
            if result.is_none() {
                result = receive.poll(&mut reader).unwrap();
            }
            if ended && result.is_some() {
                break;
            }
        }
        let result = result.expect("bounded incremental transfer did not complete");
        assert!(ended);
        assert_eq!(result.body, vec![42; MAX_BODY]);
        assert_eq!(result.fds.len(), 1);
        assert_ne!(unsafe { sys::fcntl(result.fds[0].as_raw_fd(), 1) } & 1, 0);
    }
    #[test]
    fn framing_preserves_descriptor_identity_and_closes_on_exec() {
        let (mut sender, mut receiver) = UnixStream::pair().unwrap();
        let source = std::fs::File::open("/dev/null").unwrap();
        let mut body = Writer::request(SPAWN);
        body.bytes(b"opaque\xffenvironment");
        send(&mut sender, &body.0, &[source.as_raw_fd()]).unwrap();
        let packet = receive(&mut receiver).unwrap();
        assert_eq!(packet.body, body.0);
        assert_eq!(packet.fds.len(), 1);
        use std::os::unix::fs::MetadataExt;
        let received = std::fs::File::from(packet.fds.into_iter().next().unwrap());
        assert_eq!(
            received.metadata().unwrap().rdev(),
            source.metadata().unwrap().rdev()
        );
        assert_eq!(unsafe { sys::fcntl(received.as_raw_fd(), 1) } & 1, 1);
    }
    #[test]
    fn raw_compatibility_message_keeps_only_the_exact_peer_descriptors() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        let source = std::fs::File::open("/dev/null").unwrap();
        let (proof, _caller) = UnixStream::pair().unwrap();
        let bytes = *b"SDV1\x02\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";
        send_raw(
            &mut sender,
            &bytes,
            &[source.as_raw_fd(), proof.as_raw_fd()],
        )
        .unwrap();
        let mut received = [0; 20];
        let mut vector = sys::Iovec {
            base: received.as_mut_ptr().cast(),
            len: received.len(),
        };
        let mut control = [0usize; 36];
        let mut message = sys::MsgHdr {
            name: std::ptr::null_mut(),
            namelen: 0,
            iov: &raw mut vector,
            iovlen: 1,
            control: control.as_mut_ptr().cast(),
            controllen: std::mem::size_of_val(&control),
            flags: 0,
        };
        assert_eq!(
            unsafe {
                sys::recvmsg(
                    receiver.as_raw_fd(),
                    &raw mut message,
                    sys::MSG_CMSG_CLOEXEC,
                )
            },
            20
        );
        assert_eq!(received, bytes);
        let descriptors = ancillary(&control, &message).unwrap();
        assert_eq!(descriptors.len(), 2);
        for (got, original) in descriptors
            .iter()
            .zip([source.as_raw_fd(), proof.as_raw_fd()])
        {
            let got_metadata = sys::metadata(got.as_raw_fd()).unwrap();
            let original_metadata = sys::metadata(original).unwrap();
            assert_eq!(
                (got_metadata.dev(), got_metadata.ino()),
                (original_metadata.dev(), original_metadata.ino())
            );
            assert_eq!(unsafe { sys::fcntl(got.as_raw_fd(), 1) } & 1, 1);
        }
        sender.shutdown(std::net::Shutdown::Both).unwrap();
        receiver.shutdown(std::net::Shutdown::Both).unwrap();
        proof.shutdown(std::net::Shutdown::Both).unwrap();
    }
    #[test]
    fn decoder_rejects_truncation_unknown_versions_and_trailing_fields() {
        assert!(Reader(b"SDL2\x0a").operation().is_err());
        assert!(Reader(b"SDL").operation().is_err());
        assert!(Reader(&[3, 0, 0, 0, 1, 2]).bytes().is_err());
        assert!(Reader(&[1]).finish().is_err());
        let (mut sender, mut receiver) = UnixStream::pair().unwrap();
        sender
            .write_all(&((MAX_BODY + 1) as u32).to_le_bytes())
            .unwrap();
        assert!(receive(&mut receiver).is_err());
    }
}

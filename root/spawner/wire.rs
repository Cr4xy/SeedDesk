//! The spawner's version-one protocol over the shared framing in `frame.rs`.
//! Payload strings are opaque bytes.
use super::frame::{ancillary, MAX_BODY};
pub use super::frame::{invalid, receive, send, Packet};
use super::sys;
use std::{
    io::{self, Read},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::net::UnixStream,
};
pub const MAGIC: &[u8; 4] = b"SDL1";
/// The opcodes still served. Older protocol versions assigned 10-22 and 24-30
/// to operations this component no longer offers; an installed peer may still
/// send them, so they are refused as unknown and never reused.
pub const OPENED_LOGIN: u8 = 23;
/// A display manager's login prepared with login contract 2: its leader
/// leaves the scope for `login-leader` and the broker's group is
/// protected from memory reclaim. The frame is `OPENED_LOGIN`'s.
pub const OPENED_LOGIN_V2: u8 = 31;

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
                    ));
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

#[derive(Default)]
pub struct Writer(pub Vec<u8>);
impl Writer {
    #[cfg(test)]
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
    use crate::frame::{aligned, send_raw, MAX_FDS};
    use std::io::Write;
    use std::os::fd::AsFd;

    /// A nonblocking writer that sends one frame in bounded steps, so the test
    /// can interleave it with `Incoming` on the same thread.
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
                        ));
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
        assert_ne!(sys::descriptor_flags(result.fds[0].as_fd()).unwrap() & 1, 0);
    }
    #[test]
    fn framing_preserves_descriptor_identity_and_closes_on_exec() {
        let (mut sender, mut receiver) = UnixStream::pair().unwrap();
        let source = std::fs::File::open("/dev/null").unwrap();
        let mut body = Writer::request(OPENED_LOGIN);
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
        assert_eq!(sys::descriptor_flags(received.as_fd()).unwrap() & 1, 1);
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
            assert_eq!(sys::descriptor_flags(got.as_fd()).unwrap() & 1, 1);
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

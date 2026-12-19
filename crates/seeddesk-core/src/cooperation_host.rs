//! Generic control transport for a broker-retained cooperation process.
//!
//! Channel names and declarations are data for the accepted helper. They never
//! establish launch identity or select an executable in the broker.

use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::application_cooperation::{CooperationRegistry, MAX_REGISTRY_BYTES};
use crate::desktop_protocol::MAX_DESKTOP_SERVICE_REQUESTS;

pub const SERVICE: &str = "cooperation_host";
pub const VERSION: u32 = 1;
pub const HOST_ARGUMENT: &str = "--cooperation-host";
const MAX_CONTROL_BYTES: usize = MAX_REGISTRY_BYTES as usize + 16 * 1024;
const MAX_CONTROL_DESCRIPTORS: usize = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    RegisterLaunch {
        service: String,
        version: u32,
        registry: CooperationRegistry,
        registry_path: PathBuf,
        separate: bool,
    },
}

impl Request {
    pub fn validate(&self) -> Result<()> {
        let Self::RegisterLaunch {
            service,
            version,
            registry,
            registry_path,
            ..
        } = self;
        registry.validate()?;
        validate_path(registry_path)?;
        ensure!(
            service == SERVICE && *version == VERSION,
            "unsupported cooperation request"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostBusIdentity {
    pub socket_path: PathBuf,
    pub socket_device: u64,
    pub socket_inode: u64,
    pub guid: String,
    pub peer_pid: u32,
    pub peer_start_ticks: u64,
}

impl HostBusIdentity {
    fn validate(&self) -> Result<()> {
        validate_path(&self.socket_path)?;
        ensure!(
            self.socket_device != 0 && self.socket_inode != 0,
            "invalid registered bus socket identity"
        );
        ensure!(
            self.guid.len() == 32 && self.guid.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid registered bus GUID"
        );
        ensure!(
            self.peer_pid != 0 && self.peer_start_ticks != 0,
            "invalid registered bus incarnation"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostControl {
    /// Exactly two descriptors: the connected bus and the client's lease end.
    RegisterLaunch {
        lease: u64,
        bus: HostBusIdentity,
        registry: CooperationRegistry,
        registry_path: PathBuf,
        separate: bool,
        /// Broker-verified application ID (sole route provider identity; empty provides no route).
        #[serde(default)]
        application: String,
    },
    // An empty struct makes deny_unknown_fields apply to this tagged body.
    Stop {},
}

impl HostControl {
    pub fn lease(&self) -> Option<u64> {
        match self {
            Self::RegisterLaunch { lease, .. } => Some(*lease),
            Self::Stop {} => None,
        }
    }

    fn validate(&self, descriptors: usize) -> Result<()> {
        if let Some(lease) = self.lease() {
            ensure!(lease != 0, "invalid cooperation lease");
        }
        let expected = match self {
            Self::RegisterLaunch {
                bus,
                registry,
                registry_path,
                application,
                ..
            } => {
                bus.validate()?;
                registry.validate()?;
                validate_path(registry_path)?;
                if !application.is_empty() {
                    crate::desktop_protocol::validate_identifier(
                        application,
                        "cooperation launch application",
                    )?;
                }
                2
            }
            Self::Stop {} => 0,
        };
        ensure!(
            descriptors == expected,
            "wrong cooperation control descriptor count"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostReply {
    /// All aliases are ready before this acknowledgement.
    Ready {
        lease: u64,
    },
    Refused {
        lease: u64,
    },
}

impl HostReply {
    pub fn lease(&self) -> u64 {
        match self {
            Self::Ready { lease } | Self::Refused { lease } => *lease,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Ready {
        observer: crate::process_facts::ProcessReference,
    },
    Refused {},
}

fn validate_path(path: &std::path::Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    ensure!(
        path.is_absolute() && bytes.len() <= 4096 && !bytes.contains(&0),
        "invalid cooperation declaration path"
    );
    Ok(())
}

/// Register a launch after the broker acknowledged its original bus proof.
/// The accepted holder validates the immutable declaration before this call.
pub fn launch_stream(
    registry: &CooperationRegistry,
    registry_path: &std::path::Path,
    bus: &OwnedFd,
) -> Result<(UnixStream, crate::process_facts::ProcessReference)> {
    let request = Request::RegisterLaunch {
        service: SERVICE.into(),
        version: VERSION,
        registry: registry.clone(),
        registry_path: registry_path.to_owned(),
        separate: false,
    };
    request.validate()?;
    // SAFETY: getuid only reads this process's account identity.
    let path = crate::desktop_service::socket_path(unsafe { libc::getuid() });
    let answer = crate::desktop_service::call_with_request_and_reply_descriptor(
        &path,
        &serde_json::to_vec(&request)?,
        bus,
        Duration::from_secs(30),
    )?;
    ready_answer(answer)
}

fn ready_answer(
    answer: crate::desktop_service::ServiceAnswer,
) -> Result<(UnixStream, crate::process_facts::ProcessReference)> {
    let Reply::Ready { observer } = serde_json::from_slice::<Reply>(&answer.body)? else {
        bail!("cooperation source unavailable");
    };
    ensure!(
        observer.pid != 0 && observer.start_ticks != 0,
        "invalid cooperation observer incarnation"
    );
    Ok((
        UnixStream::from(
            answer
                .descriptor
                .context("cooperation answer omitted its lease")?,
        ),
        observer,
    ))
}

/// One incremental control frame. Each read returns without waiting for missing
/// bytes, even when the stream itself is in blocking mode. Drop after an error.
#[derive(Default)]
pub struct ControlReader {
    header: [u8; 4],
    header_read: usize,
    body: Vec<u8>,
    body_read: usize,
    descriptors: Vec<OwnedFd>,
}

impl ControlReader {
    pub fn read(&mut self, stream: &UnixStream) -> Result<Option<(HostControl, Vec<OwnedFd>)>> {
        let result = self.read_inner(stream);
        if result.is_err() {
            // A partial frame must not retain lease descriptors on failure.
            *self = Self::default();
        }
        result
    }

    fn read_inner(&mut self, stream: &UnixStream) -> Result<Option<(HostControl, Vec<OwnedFd>)>> {
        while self.header_read < self.header.len() {
            let first = self.header_read == 0;
            let end = if first { 1 } else { self.header.len() };
            let Some((read, descriptors)) =
                read_control_part(stream, &mut self.header[self.header_read..end], first)?
            else {
                return Ok(None);
            };
            self.header_read += read;
            self.descriptors.extend(descriptors);
        }
        if self.body.is_empty() {
            let length = u32::from_le_bytes(self.header) as usize;
            ensure!(
                length != 0 && length <= MAX_CONTROL_BYTES,
                "invalid cooperation control frame length"
            );
            self.body.try_reserve_exact(length)?;
            self.body.resize(length, 0);
        }
        while self.body_read < self.body.len() {
            let Some((read, _)) =
                read_control_part(stream, &mut self.body[self.body_read..], false)?
            else {
                return Ok(None);
            };
            self.body_read += read;
        }
        let control: HostControl = serde_json::from_slice(&self.body)?;
        control.validate(self.descriptors.len())?;
        let descriptors = std::mem::take(&mut self.descriptors);
        *self = Self::default();
        Ok(Some((control, descriptors)))
    }
}

fn read_control_part(
    stream: &UnixStream,
    bytes: &mut [u8],
    first: bool,
) -> Result<Option<(usize, Vec<OwnedFd>)>> {
    let mut ancillary = [0usize; 8];
    let mut vector = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    loop {
        // SAFETY: zero is the empty msghdr; all referenced buffers live below.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &raw mut vector;
        message.msg_iovlen = 1;
        message.msg_control = ancillary.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&ancillary);
        // SAFETY: bounded, writable iovec and aligned ancillary storage remain
        // alive throughout recvmsg. DONTWAIT never changes the shared FD flags.
        let received = unsafe {
            libc::recvmsg(
                stream.as_raw_fd(),
                &raw mut message,
                libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
            )
        };
        if received < 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return Ok(None),
                _ => return Err(error.into()),
            }
        }
        let mut descriptors = Vec::new();
        let mut valid = true;
        // SAFETY: recvmsg produced bounded, aligned ancillary storage. Own every
        // delivered FD before rejecting, including misplaced/truncated tables.
        unsafe {
            let mut entry = libc::CMSG_FIRSTHDR(&message);
            while !entry.is_null() {
                let fixed = libc::CMSG_LEN(0) as usize;
                if (*entry).cmsg_len < fixed {
                    valid = false;
                    break;
                }
                if (*entry).cmsg_level == libc::SOL_SOCKET && (*entry).cmsg_type == libc::SCM_RIGHTS
                {
                    let bytes = (*entry).cmsg_len - fixed;
                    valid &= bytes.is_multiple_of(std::mem::size_of::<libc::c_int>());
                    for index in 0..bytes / std::mem::size_of::<libc::c_int>() {
                        descriptors.push(OwnedFd::from_raw_fd(
                            libc::CMSG_DATA(entry)
                                .cast::<libc::c_int>()
                                .add(index)
                                .read(),
                        ));
                    }
                } else {
                    valid = false;
                }
                entry = libc::CMSG_NXTHDR(&message, entry);
            }
        }
        ensure!(
            valid
                && message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0
                && descriptors.len() <= MAX_CONTROL_DESCRIPTORS
                && (first || descriptors.is_empty()),
            "invalid cooperation control descriptors"
        );
        ensure!(received != 0, "cooperation control socket closed");
        return Ok(Some((received as usize, descriptors)));
    }
}

struct PendingReply {
    header: [u8; 4],
    body: Vec<u8>,
    written: usize,
}

/// A finite acknowledgement queue. Poll for POLLOUT while wants_write is true.
#[derive(Default)]
pub struct ReplyWriter {
    pending: VecDeque<PendingReply>,
}

impl ReplyWriter {
    pub fn enqueue(&mut self, reply: HostReply) -> Result<()> {
        ensure!(reply.lease() != 0, "invalid cooperation reply lease");
        ensure!(
            self.pending.len() < MAX_DESKTOP_SERVICE_REQUESTS,
            "cooperation acknowledgement queue is full"
        );
        let body = serde_json::to_vec(&reply)?;
        ensure!(
            body.len() <= MAX_CONTROL_BYTES,
            "cooperation control exceeds its transport bound"
        );
        self.pending.push_back(PendingReply {
            header: (body.len() as u32).to_le_bytes(),
            body,
            written: 0,
        });
        Ok(())
    }

    pub fn wants_write(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Send at most one maximum frame's bytes, retaining partial output for the
    /// next host turn. A full socket is ordinary backpressure, not an error.
    pub fn flush(&mut self, stream: &UnixStream) -> Result<()> {
        self.flush_with_budget(stream, MAX_CONTROL_BYTES + 4)
    }

    fn flush_with_budget(&mut self, stream: &UnixStream, mut budget: usize) -> Result<()> {
        while budget != 0 {
            let Some(reply) = self.pending.front_mut() else {
                break;
            };
            let bytes = if reply.written < reply.header.len() {
                &reply.header[reply.written..]
            } else {
                &reply.body[reply.written - reply.header.len()..]
            };
            let length = bytes.len().min(budget);
            // SAFETY: the initialized slice remains alive throughout send.
            let sent = unsafe {
                libc::send(
                    stream.as_raw_fd(),
                    bytes.as_ptr().cast(),
                    length,
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            if sent < 0 {
                let error = io::Error::last_os_error();
                match error.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => return Ok(()),
                    _ => return Err(error.into()),
                }
            }
            ensure!(sent != 0, "cooperation control socket closed while sending");
            reply.written += sent as usize;
            budget -= sent as usize;
            if reply.written == reply.header.len() + reply.body.len() {
                self.pending.pop_front();
            }
        }
        Ok(())
    }
}

pub fn send_control(
    stream: &UnixStream,
    control: &HostControl,
    descriptors: &[BorrowedFd<'_>],
) -> Result<()> {
    control.validate(descriptors.len())?;
    send_frame(stream, control, descriptors)
}

pub fn receive_control(stream: &UnixStream) -> Result<(HostControl, Vec<OwnedFd>)> {
    let (control, descriptors): (HostControl, _) = receive_frame(stream)?;
    control.validate(descriptors.len())?;
    Ok((control, descriptors))
}

pub fn send_reply(stream: &UnixStream, reply: &HostReply) -> Result<()> {
    ensure!(reply.lease() != 0, "invalid cooperation reply lease");
    send_frame(stream, reply, &[])
}

pub fn receive_reply(stream: &UnixStream) -> Result<HostReply> {
    let (reply, descriptors): (HostReply, _) = receive_frame(stream)?;
    ensure!(
        descriptors.is_empty() && reply.lease() != 0,
        "invalid cooperation acknowledgement"
    );
    Ok(reply)
}

// Read ancillary data at exactly the frame's first byte. Reading one byte with
// recvmsg prevents adjacent stream frames from sharing an SCM_RIGHTS table.
fn send_frame<T: Serialize>(
    mut stream: &UnixStream,
    value: &T,
    descriptors: &[BorrowedFd<'_>],
) -> Result<()> {
    let body = serde_json::to_vec(value)?;
    ensure!(
        body.len() <= MAX_CONTROL_BYTES && descriptors.len() <= MAX_CONTROL_DESCRIPTORS,
        "cooperation control exceeds its transport bound"
    );
    let header = (body.len() as u32).to_le_bytes();
    let mut first = header[0];
    let mut vector = libc::iovec {
        iov_base: (&raw mut first).cast(),
        iov_len: 1,
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut vector;
    message.msg_iovlen = 1;
    let mut ancillary = [0usize; 8];
    if !descriptors.is_empty() {
        let bytes = descriptors.len() * std::mem::size_of::<libc::c_int>();
        message.msg_control = ancillary.as_mut_ptr().cast();
        message.msg_controllen = unsafe { libc::CMSG_SPACE(bytes as u32) } as usize;
        // SAFETY: aligned ancillary storage holds the header and at most two FDs.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(bytes as u32) as usize;
            let data = libc::CMSG_DATA(header).cast::<libc::c_int>();
            for (index, descriptor) in descriptors.iter().enumerate() {
                data.add(index).write(descriptor.as_raw_fd());
            }
        }
    }
    loop {
        // SAFETY: all buffers and borrowed descriptors live throughout sendmsg.
        let sent = unsafe { libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
        if sent == 1 {
            break;
        }
        let error = io::Error::last_os_error();
        if sent < 0 && error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if sent < 0 {
            return Err(error.into());
        }
        bail!("cooperation control socket closed while sending");
    }
    stream.write_all(&header[1..])?;
    stream.write_all(&body)?;
    Ok(())
}

fn receive_frame<T: DeserializeOwned>(mut stream: &UnixStream) -> Result<(T, Vec<OwnedFd>)> {
    let mut header = [0u8; 4];
    let mut ancillary = [0usize; 8];
    let mut vector = libc::iovec {
        iov_base: header.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut vector;
    message.msg_iovlen = 1;
    message.msg_control = ancillary.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&ancillary);
    let received = loop {
        // SAFETY: initialized writable buffers remain alive throughout recvmsg.
        let result =
            unsafe { libc::recvmsg(stream.as_raw_fd(), &raw mut message, libc::MSG_CMSG_CLOEXEC) };
        if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break result;
    };
    if received < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut descriptors = Vec::new();
    let mut valid = true;
    // SAFETY: recvmsg initialized bounded, aligned control storage. Take every
    // delivered FD before rejecting so malformed frames cannot leak them.
    unsafe {
        let mut entry = libc::CMSG_FIRSTHDR(&message);
        while !entry.is_null() {
            let fixed = libc::CMSG_LEN(0) as usize;
            if (*entry).cmsg_len < fixed {
                valid = false;
                break;
            }
            if (*entry).cmsg_level == libc::SOL_SOCKET && (*entry).cmsg_type == libc::SCM_RIGHTS {
                let bytes = (*entry).cmsg_len - fixed;
                valid &= bytes.is_multiple_of(std::mem::size_of::<libc::c_int>());
                for index in 0..bytes / std::mem::size_of::<libc::c_int>() {
                    descriptors.push(OwnedFd::from_raw_fd(
                        libc::CMSG_DATA(entry)
                            .cast::<libc::c_int>()
                            .add(index)
                            .read(),
                    ));
                }
            } else {
                valid = false;
            }
            entry = libc::CMSG_NXTHDR(&message, entry);
        }
    }
    ensure!(
        valid
            && message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0
            && descriptors.len() <= MAX_CONTROL_DESCRIPTORS,
        "invalid cooperation control descriptors"
    );
    ensure!(received == 1, "cooperation control socket closed");
    stream.read_exact(&mut header[1..])?;
    let length = u32::from_le_bytes(header) as usize;
    ensure!(
        length != 0 && length <= MAX_CONTROL_BYTES,
        "invalid cooperation control frame length"
    );
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body)?;
    Ok((serde_json::from_slice(&body)?, descriptors))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    fn sample_register_launch(lease: u64) -> HostControl {
        HostControl::RegisterLaunch {
            lease,
            bus: HostBusIdentity {
                socket_path: PathBuf::from("/run/user/1000/fixture-bus"),
                socket_device: 1,
                socket_inode: 2,
                guid: "0123456789abcdef0123456789abcdef".into(),
                peer_pid: 42,
                peer_start_ticks: 99,
            },
            registry: CooperationRegistry::default(),
            registry_path: PathBuf::from("/run/user/1000/fixture-registry.json"),
            separate: false,
            application: String::new(),
        }
    }

    fn send_test_byte(stream: &UnixStream, byte: u8, descriptors: &[BorrowedFd<'_>]) {
        let mut byte = byte;
        let mut vector = libc::iovec {
            iov_base: (&raw mut byte).cast(),
            iov_len: 1,
        };
        let mut ancillary = [0usize; 8];
        // SAFETY: zero is the empty msghdr; the buffers below live until sendmsg.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &raw mut vector;
        message.msg_iovlen = 1;
        if !descriptors.is_empty() {
            let bytes = descriptors.len() * std::mem::size_of::<libc::c_int>();
            assert!(descriptors.len() <= MAX_CONTROL_DESCRIPTORS + 1);
            message.msg_control = ancillary.as_mut_ptr().cast();
            // SAFETY: aligned ancillary storage holds the bounded descriptor table.
            unsafe {
                message.msg_controllen = libc::CMSG_SPACE(bytes as u32) as usize;
                let header = libc::CMSG_FIRSTHDR(&message);
                (*header).cmsg_level = libc::SOL_SOCKET;
                (*header).cmsg_type = libc::SCM_RIGHTS;
                (*header).cmsg_len = libc::CMSG_LEN(bytes as u32) as usize;
                let data = libc::CMSG_DATA(header).cast::<libc::c_int>();
                for (index, descriptor) in descriptors.iter().enumerate() {
                    data.add(index).write(descriptor.as_raw_fd());
                }
            }
        }
        // SAFETY: all buffers and borrowed descriptors live throughout sendmsg.
        assert_eq!(
            unsafe { libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) },
            1
        );
    }

    #[test]
    fn incremental_control_reader_retains_fragments_and_exact_descriptor_boundaries() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        let (bus_peer, bus) = UnixStream::pair().unwrap();
        let (lease, endpoint) = UnixStream::pair().unwrap();
        let control = sample_register_launch(19);
        let body = serde_json::to_vec(&control).unwrap();
        let header = (body.len() as u32).to_le_bytes();
        let mut reader = ControlReader::default();
        // Both streams remain blocking; each incomplete read must still return.
        assert!(reader.read(&receiver).unwrap().is_none());
        send_test_byte(&sender, header[0], &[bus.as_fd(), endpoint.as_fd()]);
        drop(bus);
        drop(endpoint);
        assert!(reader.read(&receiver).unwrap().is_none());
        assert_eq!(reader.descriptors.len(), 2);
        // SAFETY: F_GETFD reads flags of the owned, open descriptor.
        assert_ne!(
            unsafe { libc::fcntl(reader.descriptors[0].as_raw_fd(), libc::F_GETFD) }
                & libc::FD_CLOEXEC,
            0
        );
        for byte in header[1..].iter().chain(&body[..body.len() - 1]) {
            sender.write_all(&[*byte]).unwrap();
            assert!(reader.read(&receiver).unwrap().is_none());
        }
        sender.write_all(&body[body.len() - 1..]).unwrap();
        send_control(&sender, &HostControl::Stop {}, &[]).unwrap();
        let (received, descriptors) = reader.read(&receiver).unwrap().unwrap();
        assert_eq!(received.lease(), Some(19));
        assert_eq!(descriptors.len(), 2);
        let (next, empty) = reader.read(&receiver).unwrap().unwrap();
        assert!(matches!(next, HostControl::Stop {}));
        assert!(empty.is_empty());
        drop(descriptors);
        assert_eq!((&bus_peer).read(&mut [0]).unwrap(), 0);
        assert_eq!((&lease).read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn incremental_control_reader_releases_partial_descriptors_on_eof_or_drop() {
        for fail_with_eof in [false, true] {
            let (sender, receiver) = UnixStream::pair().unwrap();
            let (lease, endpoint) = UnixStream::pair().unwrap();
            let mut reader = ControlReader::default();
            send_test_byte(&sender, 16, &[endpoint.as_fd()]);
            drop(endpoint);
            assert!(reader.read(&receiver).unwrap().is_none());
            if fail_with_eof {
                drop(sender);
                assert!(reader.read(&receiver).is_err());
                assert!(reader.descriptors.is_empty());
            }
            drop(reader);
            assert_eq!((&lease).read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn incremental_control_reader_rejects_late_excess_or_unexpected_descriptors() {
        // Rights on the second header byte or inside the body are misplaced.
        for prefix in [vec![16], 16u32.to_le_bytes().to_vec()] {
            let (mut sender, receiver) = UnixStream::pair().unwrap();
            let (lease, endpoint) = UnixStream::pair().unwrap();
            let mut reader = ControlReader::default();
            sender.write_all(&prefix).unwrap();
            assert!(reader.read(&receiver).unwrap().is_none());
            send_test_byte(&sender, 0, &[endpoint.as_fd()]);
            drop(endpoint);
            assert!(reader.read(&receiver).is_err());
            assert_eq!((&lease).read(&mut [0]).unwrap(), 0);
        }
        // RegisterLaunch expects two FDs; Stop expects none. Both reject a wrong table.
        for (control, count) in [(sample_register_launch(1), 1), (HostControl::Stop {}, 2)] {
            let (sender, receiver) = UnixStream::pair().unwrap();
            let (lease, endpoint) = UnixStream::pair().unwrap();
            let descriptors = vec![endpoint.as_fd(); count];
            send_frame(&sender, &control, &descriptors).unwrap();
            drop(endpoint);
            assert!(ControlReader::default().read(&receiver).is_err());
            assert_eq!((&lease).read(&mut [0]).unwrap(), 0);
        }
        let (sender, receiver) = UnixStream::pair().unwrap();
        let (lease, endpoint) = UnixStream::pair().unwrap();
        send_test_byte(
            &sender,
            16,
            &[endpoint.as_fd(); MAX_CONTROL_DESCRIPTORS + 1],
        );
        drop(endpoint);
        assert!(ControlReader::default().read(&receiver).is_err());
        assert_eq!((&lease).read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn incremental_control_reader_rejects_bad_lengths_bodies_and_truncation() {
        for length in [0, MAX_CONTROL_BYTES as u32 + 1, u32::MAX] {
            let (mut sender, receiver) = UnixStream::pair().unwrap();
            sender.write_all(&length.to_le_bytes()).unwrap();
            assert!(ControlReader::default().read(&receiver).is_err());
        }
        for body in [
            br#"{"operation":"foreign"}"#.as_slice(),
            br#"{"operation":"stop","extra":true}"#,
            b"invalid json",
        ] {
            let (mut sender, receiver) = UnixStream::pair().unwrap();
            sender
                .write_all(&(body.len() as u32).to_le_bytes())
                .unwrap();
            sender.write_all(body).unwrap();
            assert!(ControlReader::default().read(&receiver).is_err());
        }
        let body = serde_json::to_vec(&HostControl::Stop {}).unwrap();
        assert_eq!(body, br#"{"operation":"stop"}"#);
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&body);
        for length in [0, 1, 3, 4, frame.len() - 1] {
            let (mut sender, receiver) = UnixStream::pair().unwrap();
            sender.write_all(&frame[..length]).unwrap();
            drop(sender);
            assert!(ControlReader::default().read(&receiver).is_err());
        }
    }

    #[test]
    fn incremental_reply_writer_preserves_split_headers_bodies_and_order() {
        let (sender, mut receiver) = UnixStream::pair().unwrap();
        let replies = [
            HostReply::Ready { lease: 1 },
            HostReply::Refused { lease: 2 },
        ];
        let mut expected = Vec::new();
        let mut writer = ReplyWriter::default();
        assert!(!writer.wants_write());
        for reply in &replies {
            let body = serde_json::to_vec(reply).unwrap();
            expected.extend_from_slice(&(body.len() as u32).to_le_bytes());
            expected.extend_from_slice(&body);
            writer.enqueue(reply.clone()).unwrap();
        }
        let mut received = Vec::new();
        // End inside the first header, then inside the first body. The same
        // bounded flush path handles genuine short sends and socket pressure.
        for budget in [2, 3] {
            writer.flush_with_budget(&sender, budget).unwrap();
            assert!(writer.wants_write());
            let mut bytes = vec![0; budget];
            receiver.read_exact(&mut bytes).unwrap();
            received.extend_from_slice(&bytes);
        }
        writer.flush(&sender).unwrap();
        assert!(!writer.wants_write());
        let mut remainder = vec![0; expected.len() - received.len()];
        receiver.read_exact(&mut remainder).unwrap();
        received.extend_from_slice(&remainder);
        assert_eq!(received, expected);
        writer.flush(&sender).unwrap();
    }

    #[test]
    fn incremental_reply_writer_bounds_queue_and_returns_on_full_socket() {
        let (sender, mut receiver) = UnixStream::pair().unwrap();
        let size: libc::c_int = 4096;
        // SAFETY: setsockopt reads one initialized integer of its exact size.
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    sender.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&raw const size).cast(),
                    std::mem::size_of_val(&size) as libc::socklen_t,
                )
            },
            0
        );
        let filler = [0xA5u8; 4096];
        let mut filled = 0;
        loop {
            // SAFETY: send reads only the initialized filler slice.
            let sent = unsafe {
                libc::send(
                    sender.as_raw_fd(),
                    filler.as_ptr().cast(),
                    filler.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            if sent < 0 {
                assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
                break;
            }
            assert!(sent > 0);
            filled += sent as usize;
            assert!(filled <= MAX_CONTROL_BYTES, "test socket did not fill");
        }
        let mut writer = ReplyWriter::default();
        assert!(writer.enqueue(HostReply::Ready { lease: 0 }).is_err());
        for lease in 1..=MAX_DESKTOP_SERVICE_REQUESTS as u64 {
            writer.enqueue(HostReply::Ready { lease }).unwrap();
        }
        assert!(writer.enqueue(HostReply::Refused { lease: 99 }).is_err());
        writer.flush(&sender).unwrap();
        assert!(writer.wants_write());
        let mut bytes = vec![0; filled];
        receiver.read_exact(&mut bytes).unwrap();
        assert!(bytes.iter().all(|byte| *byte == 0xA5));
        // Drain a bounded amount each turn, without assuming how many small
        // messages this kernel accounts for in the socket's send buffer.
        for lease in 1..=MAX_DESKTOP_SERVICE_REQUESTS as u64 {
            writer.flush(&sender).unwrap();
            assert_eq!(
                receive_reply(&receiver).unwrap(),
                HostReply::Ready { lease }
            );
        }
        assert!(!writer.wants_write());
        writer.enqueue(HostReply::Refused { lease: 99 }).unwrap();
        writer.flush(&sender).unwrap();
        assert_eq!(
            receive_reply(&receiver).unwrap(),
            HostReply::Refused { lease: 99 }
        );
        drop(receiver);
        writer.enqueue(HostReply::Ready { lease: 100 }).unwrap();
        assert!(writer.flush(&sender).is_err());
    }

    #[test]
    fn control_frames_preserve_descriptor_boundaries_and_close_on_exec() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let (bus_peer, bus) = UnixStream::pair().unwrap();
        let (lease, endpoint) = UnixStream::pair().unwrap();
        let control = sample_register_launch(7);
        send_control(&sender, &control, &[bus.as_fd(), endpoint.as_fd()]).unwrap();
        send_control(&sender, &HostControl::Stop {}, &[]).unwrap();
        let (received, descriptors) = receive_control(&receiver).unwrap();
        assert_eq!(received.lease(), Some(7));
        assert_eq!(descriptors.len(), 2);
        // SAFETY: the received descriptors are open; F_GETFD changes no state.
        for descriptor in &descriptors {
            assert_ne!(
                unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
                0
            );
        }
        let (next, empty) = receive_control(&receiver).unwrap();
        assert!(matches!(next, HostControl::Stop {}));
        assert!(empty.is_empty());
        drop(bus);
        drop(endpoint);
        drop(descriptors);
        assert_eq!((&bus_peer).read(&mut [0]).unwrap(), 0);
        assert_eq!((&lease).read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn acknowledgements_match_one_nonzero_lease_and_carry_no_descriptors() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let ready = HostReply::Ready { lease: 12 };
        send_reply(&sender, &ready).unwrap();
        assert_eq!(receive_reply(&receiver).unwrap(), ready);
        assert!(send_reply(&sender, &HostReply::Ready { lease: 0 }).is_err());
        assert!(send_control(&sender, &sample_register_launch(1), &[]).is_err());
    }

    #[test]
    fn a_refused_descriptor_table_drops_every_delivered_resource() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let (lease, endpoint) = UnixStream::pair().unwrap();
        send_frame(&sender, &HostReply::Ready { lease: 1 }, &[endpoint.as_fd()]).unwrap();
        drop(endpoint);
        assert!(receive_reply(&receiver).is_err());
        assert_eq!((&lease).read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn requests_refuse_foreign_versions_fields_and_invalid_paths() {
        let ordinary = Request::RegisterLaunch {
            service: SERVICE.into(),
            version: VERSION,
            registry: CooperationRegistry::default(),
            registry_path: PathBuf::from("/run/user/1000/fixture-registry.json"),
            separate: false,
        };
        ordinary.validate().unwrap();
        let encoded = serde_json::to_vec(&ordinary).unwrap();
        serde_json::from_slice::<Request>(&encoded)
            .unwrap()
            .validate()
            .unwrap();
        for path in [PathBuf::from(""), PathBuf::from("relative/registry.json")] {
            assert!(Request::RegisterLaunch {
                service: SERVICE.into(),
                version: VERSION,
                registry: CooperationRegistry::default(),
                registry_path: path,
                separate: false,
            }
            .validate()
            .is_err());
        }
        for (service, version) in [("other", VERSION), (SERVICE, 0), (SERVICE, VERSION + 1)] {
            assert!(Request::RegisterLaunch {
                service: service.into(),
                version,
                registry: CooperationRegistry::default(),
                registry_path: PathBuf::from("/run/user/1000/fixture-registry.json"),
                separate: false,
            }
            .validate()
            .is_err());
        }
        assert!(serde_json::from_str::<Request>(r#"{"operation":"register_launch","service":"cooperation_host","version":1,"registry":{"version":1,"mpris_names":[],"input_method_names":[]},"registry_path":"/run/user/1000/registry.json","separate":false,"pid":42}"#).is_err());
        assert_eq!(
            serde_json::to_vec(&Reply::Refused {}).unwrap(),
            br#"{"outcome":"refused"}"#
        );
        assert!(serde_json::from_str::<Reply>(r#"{"outcome":"refused"}"#).is_ok());
        assert!(serde_json::from_str::<Reply>(r#"{"outcome":"refused","observer":null}"#).is_err());
    }

    #[test]
    fn malformed_frame_length_is_rejected_before_allocating_a_body() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        sender.write_all(&u32::MAX.to_le_bytes()).unwrap();
        assert!(receive_reply(&receiver).is_err());
    }
}

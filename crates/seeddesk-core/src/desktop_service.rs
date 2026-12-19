//! A bounded, credential-bearing relay between application helpers and the
//! stable desktop broker.
//!
//! The broker deliberately understands none of the protocols carried here.
//! It accepts one opaque request packet, associates the socket with a tracked
//! application process tree, and hands the bytes to the active generation.
//! One optional descriptor can become a generic capture destination.  The
//! packet boundary is `SOCK_SEQPACKET`, so an `SCM_RIGHTS` descriptor can never
//! drift onto a later request when a stream read is split or coalesced.

use std::{
    fs, io,
    mem::{offset_of, size_of},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use crate::service_principal::DelegatedProcessIdentity;
pub mod launch_bus;
pub mod thread_authority;
use anyhow::{bail, Context, Result};
pub use launch_bus::{register_launch_bus, LaunchBusRegistration};
use serde::{Deserialize, Serialize};

use crate::desktop_protocol::{
    MAX_DESKTOP_SERVICE_FILE_DESCRIPTORS, MAX_DESKTOP_SERVICE_MESSAGE_BYTES,
};

const WIRE_MAGIC: &[u8; 8] = b"SDSVC002";
const HEADER_BYTES: usize = 24;
const PROCESS_WIRE_MAGIC: &[u8; 8] = b"SDSVC003";
const PROCESS_HEADER_BYTES: usize = 32;
const DELEGATED_ORIGIN: u8 = 1;
const ACTIVE_DESKTOP_ORIGIN: u8 = 1 << 1;
const REGISTER_PRINCIPAL_RELAY: u8 = 1 << 2;
const SERVICE_SOCKET_NAME: &str = "seeddesk-desktop-service";
pub const SERVICE_REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// A peer that connected to the relay and has not sent its request yet.
pub const SERVICE_REQUEST: crate::clock::Watchdog =
    crate::clock::Watchdog::named("desktop_service.request");
/// The other end of a desktop service call, which may never answer.
pub const SERVICE_CALL: crate::clock::Watchdog =
    crate::clock::Watchdog::named("desktop_service.call");
const SUBSCRIPTION_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Resolve an installed application's executable without exposing its runtime
/// directory. Generation policy authorizes the request; the broker pins the
/// active registry's inode and returns it on the requesting connection.
pub const APPLICATION_EXECUTABLE_SERVICE: &str = "application_executable";
pub const APPLICATION_EXECUTABLE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationExecutableRequest {
    pub service: String,
    pub version: u32,
    pub application: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplicationExecutableReply {
    Ready { version: u32 },
    Unavailable { version: u32, reason: String },
}

pub struct ServiceAnswer {
    pub body: Vec<u8>,
    pub descriptor: Option<OwnedFd>,
}

/// A service packet accepted by the broker.  Every owned resource is closed
/// automatically if validation or generation dispatch goes no further.
pub struct IncomingServiceCall {
    pub connection: OwnedFd,
    pub peer_pid: u32,
    /// D-Bus kernel PID of the original sender; accepted only when that process and this relay peer
    /// resolve to the same tracked launch, never as a caller-controlled substitute for kernel
    /// credentials.
    pub delegated_pid: Option<u32>,
    /// An incarnation captured by the trusted relay's authenticated transport.
    /// Legacy callers carry only `delegated_pid`, which cannot establish a
    /// persistent principal. The broker authenticates the relay independently.
    pub delegated_process: Option<DelegatedProcessIdentity>,
    /// Generic broker-only request to retain this authenticated relay's
    /// executable provenance before it begins serving an application bus.
    pub register_principal_relay: bool,
    /// Establish a generic caller/thread proof lease. Only the strict empty
    /// SDSVC003 handshake carries this; the broker interprets no feature body.
    pub thread_authority: bool,
    /// Strict broker-only publication of one exact connected private bus.
    pub register_launch_bus: bool,
    /// Wire request only: the broker must verify peer_pid matches its currently owned generation
    /// process. Lets a hot-reloadable generation host a system service whose callbacks still need
    /// broker-authenticated app identity.
    pub active_desktop: bool,
    pub body: Vec<u8>,
    pub descriptor: Option<OwnedFd>,
}

struct ClientConnection {
    socket: OwnedFd,
}

impl AsRawFd for ClientConnection {
    fn as_raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
}

impl Drop for ClientConnection {
    fn drop(&mut self) {
        // Shutdown now so a concurrent fork retaining the fd until exec cannot delay broker
        // cancellation.
        shutdown_call(&self.socket);
    }
}

/// Fixed path in /run/user/{uid} (writable only by this account, visible to every launch). Abstract
/// socket names are avoided because they have no owner and any account could bind one first to
/// block broker startup.
#[must_use]
pub fn socket_path(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/{SERVICE_SOCKET_NAME}"))
}

fn sockaddr(path: &Path) -> Result<(libc::sockaddr_un, libc::socklen_t)> {
    let bytes = path.as_os_str().as_bytes();
    let mut address = unsafe {
        // SAFETY: all-zero is a valid starting representation of sockaddr_un;
        // the family and terminated path are filled immediately below.
        std::mem::zeroed::<libc::sockaddr_un>()
    };
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() {
        bail!("desktop service socket path does not fit a Unix address");
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let abstract_name = bytes.strip_prefix(b"@");
    let length = if let Some(name) = abstract_name {
        if name.is_empty() || name.len() + 1 > address.sun_path.len() {
            bail!("desktop service abstract socket name does not fit a Unix address");
        }
        for (destination, source) in address.sun_path[1..].iter_mut().zip(name) {
            *destination = *source as libc::c_char;
        }
        offset_of!(libc::sockaddr_un, sun_path)
            .checked_add(1 + name.len())
            .context("desktop service abstract address length overflow")?
    } else {
        for (destination, source) in address.sun_path.iter_mut().zip(bytes) {
            *destination = *source as libc::c_char;
        }
        offset_of!(libc::sockaddr_un, sun_path)
            .checked_add(bytes.len())
            .and_then(|length| length.checked_add(1))
            .context("desktop service socket address length overflow")?
    };
    Ok((
        address,
        libc::socklen_t::try_from(length).context("desktop service socket address is too long")?,
    ))
}

fn seqpacket_socket() -> io::Result<OwnedFd> {
    let fd = unsafe {
        // SAFETY: constant domain/type/protocol; the returned descriptor is
        // immediately owned or the OS error is returned.
        libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0)
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe {
        // SAFETY: `socket` returned this new descriptor and ownership has not
        // been transferred anywhere else.
        OwnedFd::from_raw_fd(fd)
    })
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe {
        // SAFETY: F_GETFL reads the flags of this live descriptor.
        libc::fcntl(fd, libc::F_GETFL)
    };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe {
        // SAFETY: F_SETFL updates only the status flags just read.
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK)
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn socket_error(fd: RawFd) -> io::Result<()> {
    let mut error = 0_i32;
    let mut length = libc::socklen_t::try_from(size_of::<i32>()).expect("error size fits socklen");
    if unsafe {
        // SAFETY: `error` is writable for exactly the length supplied.
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&raw mut error).cast(),
            &raw mut length,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error));
    }
    Ok(())
}

/// Bind the broker endpoint, replacing only an old socket at the exact path.
pub fn bind_listener(path: &Path, uid: u32) -> Result<OwnedFd> {
    let abstract_address = path.as_os_str().as_bytes().starts_with(b"@");
    if !abstract_address {
        let parent = path
            .parent()
            .context("desktop service socket has no parent directory")?;
        let parent_metadata = fs::symlink_metadata(parent)
            .with_context(|| format!("inspect desktop service directory {}", parent.display()))?;
        if !parent_metadata.file_type().is_dir()
            || parent_metadata.uid() != uid
            || parent_metadata.mode() & 0o077 != 0
        {
            bail!(
                "desktop service directory {} is not a private real session-user directory",
                parent.display()
            );
        }
        match fs::symlink_metadata(path) {
            // A socket something still answers on belongs to a broker that is
            // running: replacing it would take its callers away from it.
            Ok(metadata) if metadata.file_type().is_socket() && listener_answers(path)? => bail!(
                "another desktop service is already listening at {}",
                path.display()
            ),
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path)
                .with_context(|| {
                    format!("remove stale desktop service socket {}", path.display())
                })?,
            Ok(_) => bail!(
                "desktop service path {} already exists and is not a Unix socket",
                path.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect desktop service path {}", path.display()))
            }
        }
    }

    let listener = seqpacket_socket().context("create desktop service socket")?;
    let (address, length) = sockaddr(path)?;
    let bound = unsafe {
        // SAFETY: `address` is initialized for exactly `length` bytes and the
        // descriptor is a live AF_UNIX socket.
        libc::bind(
            listener.as_raw_fd(),
            (&raw const address).cast::<libc::sockaddr>(),
            length,
        )
    };
    if bound != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("bind desktop service socket {}", path.display()));
    }
    if !abstract_address {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restrict desktop service socket {}", path.display()))?;
        let metadata = fs::symlink_metadata(path)
            .with_context(|| format!("inspect desktop service socket {}", path.display()))?;
        if metadata.uid() != uid {
            let path = std::ffi::CString::new(path.as_os_str().as_bytes())
                .context("desktop service socket path contains a NUL byte")?;
            let changed = unsafe {
                // SAFETY: the path is NUL-terminated and `-1` keeps the group.
                libc::chown(path.as_ptr(), uid, u32::MAX)
            };
            if changed != 0 {
                return Err(io::Error::last_os_error())
                    .context("assign desktop service socket to the session user");
            }
        }
    }
    let listened = unsafe {
        // SAFETY: the descriptor is a bound SOCK_SEQPACKET socket.
        libc::listen(listener.as_raw_fd(), 16)
    };
    if listened != 0 {
        return Err(io::Error::last_os_error()).context("listen on desktop service socket");
    }
    Ok(listener)
}

/// Whether a listener still accepts connections at the socket file `path`.
/// A file whose listener has gone refuses the connection.
fn listener_answers(path: &Path) -> Result<bool> {
    let probe = seqpacket_socket().context("create desktop service probe socket")?;
    set_nonblocking(probe.as_raw_fd()).context("bound desktop service probe")?;
    let (address, length) = sockaddr(path)?;
    let connected = unsafe {
        // SAFETY: `address` is initialized for exactly `length` bytes.
        libc::connect(
            probe.as_raw_fd(),
            (&raw const address).cast::<libc::sockaddr>(),
            length,
        )
    };
    if connected == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        // A full backlog still belongs to a live listener.
        Some(libc::EINPROGRESS | libc::EAGAIN) => Ok(true),
        Some(libc::ECONNREFUSED | libc::ENOENT) => Ok(false),
        _ => Err(error)
            .with_context(|| format!("check the desktop service socket at {}", path.display())),
    }
}

fn peer_credentials(fd: RawFd) -> io::Result<(u32, u32)> {
    let credentials = kernel_peer_credentials(fd)?;
    if credentials.pid <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kernel returned invalid desktop service peer credentials",
        ));
    }
    let pid = u32::try_from(credentials.pid).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "desktop service peer process id is out of range",
        )
    })?;
    Ok((pid, credentials.uid))
}

/// The account of the process listening on a connected client socket. A
/// listener in another PID namespace has no process id this side can name,
/// which the kernel reports as zero; its account is still exact.
fn listener_account(fd: RawFd) -> io::Result<u32> {
    Ok(kernel_peer_credentials(fd)?.uid)
}

fn kernel_peer_credentials(fd: RawFd) -> io::Result<libc::ucred> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length =
        libc::socklen_t::try_from(size_of::<libc::ucred>()).expect("ucred size fits socklen_t");
    let result = unsafe {
        // SAFETY: the output points to a complete ucred with its exact length.
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kernel returned invalid desktop service peer credentials",
        ));
    }
    Ok(credentials)
}

fn descriptor_control_space() -> usize {
    unsafe {
        // SAFETY: CMSG_SPACE is pure size arithmetic for one integer payload.
        libc::CMSG_SPACE(u32::try_from(size_of::<RawFd>()).expect("fd size fits u32")) as usize
    }
}

fn receive_packet(fd: RawFd) -> Result<(Vec<u8>, Vec<OwnedFd>)> {
    let mut packet = vec![0_u8; PROCESS_HEADER_BYTES + MAX_DESKTOP_SERVICE_MESSAGE_BYTES];
    let mut control = vec![0_u8; descriptor_control_space()];
    let mut iovec = libc::iovec {
        iov_base: packet.as_mut_ptr().cast(),
        iov_len: packet.len(),
    };
    let mut message = libc::msghdr {
        msg_name: std::ptr::null_mut(),
        msg_namelen: 0,
        msg_iov: &raw mut iovec,
        msg_iovlen: 1,
        msg_control: control.as_mut_ptr().cast(),
        msg_controllen: control.len(),
        msg_flags: 0,
    };
    let received = unsafe {
        // SAFETY: every msghdr buffer is writable for its declared length.
        libc::recvmsg(fd, &raw mut message, libc::MSG_CMSG_CLOEXEC)
    };
    if received < 0 {
        return Err(io::Error::last_os_error()).context("read desktop service packet");
    }
    if received == 0 {
        bail!("desktop service caller closed before sending a request");
    }

    let mut descriptors = Vec::new();
    let mut ancillary_error = None;
    let mut header = unsafe {
        // SAFETY: `message` came directly from recvmsg and remains live.
        libc::CMSG_FIRSTHDR(&raw const message)
    };
    while !header.is_null() {
        let current = unsafe {
            // SAFETY: the kernel supplied this cmsghdr within `control`.
            &*header
        };
        if current.cmsg_level == libc::SOL_SOCKET && current.cmsg_type == libc::SCM_RIGHTS {
            let header_length = unsafe {
                // SAFETY: CMSG_LEN is pure size arithmetic.
                libc::CMSG_LEN(0)
            } as usize;
            if current.cmsg_len < header_length {
                ancillary_error.get_or_insert("desktop service descriptor header is truncated");
            } else {
                let bytes = current.cmsg_len - header_length;
                if !bytes.is_multiple_of(size_of::<RawFd>()) {
                    ancillary_error.get_or_insert(
                        "desktop service descriptor payload has a partial descriptor",
                    );
                } else {
                    let count = bytes / size_of::<RawFd>();
                    let data = unsafe {
                        // SAFETY: SCM_RIGHTS payload is an aligned array of
                        // `count` descriptors inside the validated cmsghdr.
                        libc::CMSG_DATA(header).cast::<RawFd>()
                    };
                    for index in 0..count {
                        let raw = unsafe {
                            // SAFETY: `index` is within the descriptor payload above.
                            *data.add(index)
                        };
                        descriptors.push(unsafe {
                            // SAFETY: descriptors delivered by SCM_RIGHTS are
                            // new receiver-owned references. Wrapping every
                            // valid record before reporting another malformed
                            // record closes them all on the error path.
                            OwnedFd::from_raw_fd(raw)
                        });
                    }
                }
            }
        } else {
            ancillary_error
                .get_or_insert("desktop service packet carried an unknown ancillary record");
        }
        header = unsafe {
            // SAFETY: the current header came from this msghdr.
            libc::CMSG_NXTHDR(&raw const message, header)
        };
    }
    if let Some(error) = ancillary_error {
        bail!(error);
    }
    if message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 {
        bail!("desktop service packet or descriptors were truncated");
    }
    packet.truncate(usize::try_from(received).context("negative service packet length")?);
    Ok((packet, descriptors))
}

#[cfg(test)]
fn decode_packet(packet: &[u8], descriptors: &[OwnedFd]) -> Result<(Vec<u8>, Option<u32>, bool)> {
    let (body, pid, _, active, _, _, _) = decode_process_packet(packet, descriptors)?;
    Ok((body, pid, active))
}

type DecodedProcessPacket = (
    Vec<u8>,
    Option<u32>,
    Option<DelegatedProcessIdentity>,
    bool,
    bool,
    bool,
    bool,
);

fn decode_process_packet(packet: &[u8], descriptors: &[OwnedFd]) -> Result<DecodedProcessPacket> {
    if packet.len() < HEADER_BYTES {
        bail!("desktop service packet has no supported wire header");
    }
    let header_bytes = if &packet[..8] == WIRE_MAGIC {
        HEADER_BYTES
    } else if &packet[..8] == PROCESS_WIRE_MAGIC && packet.len() >= PROCESS_HEADER_BYTES {
        PROCESS_HEADER_BYTES
    } else {
        bail!("desktop service packet has no supported wire header")
    };
    let flags = packet[13];
    let registration =
        header_bytes == PROCESS_HEADER_BYTES && flags & REGISTER_PRINCIPAL_RELAY != 0;
    let allowed_flags = DELEGATED_ORIGIN
        | ACTIVE_DESKTOP_ORIGIN
        | if header_bytes == PROCESS_HEADER_BYTES {
            REGISTER_PRINCIPAL_RELAY
                | thread_authority::CALLER_THREAD_AUTHORITY
                | launch_bus::REGISTER_LAUNCH_BUS
        } else {
            0
        };
    if flags & !allowed_flags != 0
        || packet[14..16].iter().any(|byte| *byte != 0)
        || packet[20..HEADER_BYTES].iter().any(|byte| *byte != 0)
    {
        bail!("desktop service packet uses reserved header bits");
    }
    let body_length = u32::from_le_bytes(
        packet[8..12]
            .try_into()
            .expect("the fixed packet header holds a u32"),
    ) as usize;
    if body_length > MAX_DESKTOP_SERVICE_MESSAGE_BYTES || packet.len() != header_bytes + body_length
    {
        bail!("desktop service packet states an invalid body length");
    }
    let stated_descriptors = usize::from(packet[12]);
    if stated_descriptors > MAX_DESKTOP_SERVICE_FILE_DESCRIPTORS
        || stated_descriptors != descriptors.len()
    {
        bail!("desktop service packet descriptor count does not match SCM_RIGHTS");
    }
    let delegated_pid = u32::from_le_bytes(
        packet[16..20]
            .try_into()
            .expect("the fixed packet header holds a delegated PID"),
    );
    let delegated_pid = match (flags & DELEGATED_ORIGIN != 0, delegated_pid) {
        (true, pid) if pid != 0 => Some(pid),
        (false, 0) => None,
        _ => bail!("desktop service packet states an invalid delegated process"),
    };
    let bus_registration = flags & launch_bus::REGISTER_LAUNCH_BUS != 0;
    let delegated_process = if bus_registration {
        if header_bytes != PROCESS_HEADER_BYTES
            || flags != launch_bus::REGISTER_LAUNCH_BUS
            || stated_descriptors != 1
            || delegated_pid.is_some()
            || packet[24..32].iter().any(|byte| *byte != 0)
        {
            bail!("bus registration contains unexpected request data");
        }
        launch_bus::Registration::decode(&packet[header_bytes..])?;
        None
    } else if registration {
        if flags != REGISTER_PRINCIPAL_RELAY
            || body_length != 0
            || stated_descriptors != 0
            || delegated_pid.is_some()
            || packet[24..32].iter().any(|byte| *byte != 0)
        {
            bail!("relay registration contains unexpected request data")
        }
        None
    } else if header_bytes == PROCESS_HEADER_BYTES {
        let identity = DelegatedProcessIdentity {
            pid: delegated_pid.context("process-attested packet has no delegated PID")?,
            start_ticks: u64::from_le_bytes(
                packet[24..32].try_into().expect("fixed process birth"),
            ),
        };
        identity.validate()?;
        Some(identity)
    } else {
        None
    };
    let authority = flags & thread_authority::CALLER_THREAD_AUTHORITY != 0;
    if authority
        && (registration
            || delegated_process.is_none()
            || body_length != 0
            || stated_descriptors != 0)
    {
        bail!("thread authority handshake contains unexpected request data");
    }
    Ok((
        packet[header_bytes..].to_vec(),
        delegated_pid,
        delegated_process,
        flags & ACTIVE_DESKTOP_ORIGIN != 0,
        registration,
        authority,
        bus_registration,
    ))
}

fn encoded_process_packet(
    body: &[u8],
    descriptors: usize,
    process: DelegatedProcessIdentity,
    active_desktop: bool,
) -> Result<Vec<u8>> {
    process.validate()?;
    let mut packet = encoded_packet(body, descriptors, Some(process.pid), active_desktop)?;
    packet[..8].copy_from_slice(PROCESS_WIRE_MAGIC);
    packet.splice(
        HEADER_BYTES..HEADER_BYTES,
        process.start_ticks.to_le_bytes(),
    );
    Ok(packet)
}

fn encoded_packet(
    body: &[u8],
    descriptors: usize,
    delegated_pid: Option<u32>,
    active_desktop: bool,
) -> Result<Vec<u8>> {
    if body.len() > MAX_DESKTOP_SERVICE_MESSAGE_BYTES
        || descriptors > MAX_DESKTOP_SERVICE_FILE_DESCRIPTORS
    {
        bail!("desktop service message exceeds its protocol bounds");
    }
    let mut packet = Vec::with_capacity(HEADER_BYTES + body.len());
    packet.extend_from_slice(WIRE_MAGIC);
    packet.extend_from_slice(
        &u32::try_from(body.len())
            .expect("bounded service body fits u32")
            .to_le_bytes(),
    );
    packet.push(u8::try_from(descriptors).expect("bounded descriptor count fits u8"));
    packet.push(
        (u8::from(delegated_pid.is_some()) * DELEGATED_ORIGIN)
            | (u8::from(active_desktop) * ACTIVE_DESKTOP_ORIGIN),
    );
    packet.extend_from_slice(&[0; 2]);
    packet.extend_from_slice(&delegated_pid.unwrap_or(0).to_le_bytes());
    packet.extend_from_slice(&[0; 4]);
    packet.extend_from_slice(body);
    Ok(packet)
}

fn send_packet(
    fd: RawFd,
    body: &[u8],
    descriptor: Option<RawFd>,
    delegated_pid: Option<u32>,
    active_desktop: bool,
) -> Result<()> {
    let packet = encoded_packet(
        body,
        usize::from(descriptor.is_some()),
        delegated_pid,
        active_desktop,
    )?;
    send_encoded_packet(fd, &packet, descriptor)
}

fn send_encoded_packet(fd: RawFd, packet: &[u8], descriptor: Option<RawFd>) -> Result<()> {
    let mut iovec = libc::iovec {
        iov_base: packet.as_ptr().cast_mut().cast(),
        iov_len: packet.len(),
    };
    let mut control = descriptor.map(|_| vec![0_u8; descriptor_control_space()]);
    let (control_pointer, control_length) = control
        .as_mut()
        .map_or((std::ptr::null_mut(), 0), |control| {
            (control.as_mut_ptr().cast(), control.len())
        });
    let mut message = libc::msghdr {
        msg_name: std::ptr::null_mut(),
        msg_namelen: 0,
        msg_iov: &raw mut iovec,
        msg_iovlen: 1,
        msg_control: control_pointer,
        msg_controllen: control_length,
        msg_flags: 0,
    };
    if let Some(descriptor) = descriptor {
        let header = unsafe {
            // SAFETY: the control buffer has CMSG_SPACE for one descriptor.
            libc::CMSG_FIRSTHDR(&raw const message)
        };
        if header.is_null() {
            bail!("form desktop service descriptor message");
        }
        unsafe {
            // SAFETY: the header and one-fd data area are inside `control`.
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len =
                libc::CMSG_LEN(u32::try_from(size_of::<RawFd>()).expect("fd size fits u32"))
                    as usize;
            *libc::CMSG_DATA(header).cast::<RawFd>() = descriptor;
            message.msg_controllen = (*header).cmsg_len;
        }
    }
    let sent = unsafe {
        // SAFETY: every msghdr input points into live storage for the call.
        libc::sendmsg(fd, &raw const message, libc::MSG_NOSIGNAL)
    };
    if sent < 0 {
        return Err(io::Error::last_os_error()).context("write desktop service packet");
    }
    if usize::try_from(sent).ok() != Some(packet.len()) {
        bail!("desktop service socket accepted only part of one atomic packet");
    }
    Ok(())
}

/// Accepts and validates one request; the accepted socket is nonblocking so a peer that stalls
/// before sending a full packet cannot strand this bounded reader or block the compositor.
pub fn accept_call(listener: &OwnedFd, expected_uid: u32) -> Result<IncomingServiceCall> {
    accept_call_inner(listener, expected_uid, None)
}

/// A headless relay can be dropped while its request watchdog is frozen.
/// Cancellation stops that owned read without advancing any behavior clock.
/// Only a headless session's harness asks for it.
#[cfg(any(test, feature = "harness-clock"))]
pub fn accept_call_cancellable(
    listener: &OwnedFd,
    expected_uid: u32,
    cancelled: &AtomicBool,
) -> Result<IncomingServiceCall> {
    accept_call_inner(listener, expected_uid, Some(cancelled))
}

fn accept_call_inner(
    listener: &OwnedFd,
    expected_uid: u32,
    cancelled: Option<&AtomicBool>,
) -> Result<IncomingServiceCall> {
    let connection = accept_service_connection(listener).context("accept desktop service call")?;
    read_call(connection, expected_uid, cancelled)
}

/// Accepts one connection from a blocking listener, without reading from it.
/// The accepted socket is nonblocking, as [`accept_call`] says.
pub fn accept_service_connection(listener: &OwnedFd) -> io::Result<OwnedFd> {
    let raw = unsafe {
        // SAFETY: `listener` is a live listening socket and no address output
        // is requested.
        libc::accept4(
            listener.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe {
        // SAFETY: accept4 returned this new descriptor.
        OwnedFd::from_raw_fd(raw)
    })
}

pub fn read_accepted_call(connection: OwnedFd, expected_uid: u32) -> Result<IncomingServiceCall> {
    read_call(connection, expected_uid, None)
}

fn read_call(
    connection: OwnedFd,
    expected_uid: u32,
    cancelled: Option<&AtomicBool>,
) -> Result<IncomingServiceCall> {
    let (peer_pid, peer_uid) = peer_credentials(connection.as_raw_fd())?;
    if peer_uid != expected_uid {
        bail!("desktop service peer does not belong to the login user");
    }
    let deadline = SERVICE_REQUEST.deadline(SERVICE_REQUEST_READ_TIMEOUT);
    {
        #[cfg(any(test, feature = "harness-clock"))]
        let _waiting = observed::WaitingForRequest::begin();
        wait_fd_until(
            connection.as_raw_fd(),
            libc::POLLIN,
            SERVICE_REQUEST,
            deadline,
            cancelled,
        )?;
    }
    let (packet, mut descriptors) = receive_packet(connection.as_raw_fd())?;
    #[cfg(any(test, feature = "harness-clock"))]
    observed::request_read();
    let (
        body,
        delegated_pid,
        delegated_process,
        active_desktop,
        register_principal_relay,
        thread_authority,
        register_launch_bus,
    ) = decode_process_packet(&packet, &descriptors)?;
    let descriptor = descriptors.pop();
    Ok(IncomingServiceCall {
        connection,
        peer_pid,
        delegated_pid,
        delegated_process,
        register_principal_relay,
        thread_authority,
        register_launch_bus,
        active_desktop,
        body,
        descriptor,
    })
}

pub fn answer_call(connection: &OwnedFd, body: &[u8]) -> Result<()> {
    send_packet(connection.as_raw_fd(), body, None, None, false)
}

pub fn answer_call_with_descriptor(
    connection: &OwnedFd,
    body: &[u8],
    descriptor: &OwnedFd,
) -> Result<()> {
    send_packet(
        connection.as_raw_fd(),
        body,
        Some(descriptor.as_raw_fd()),
        None,
        false,
    )
}

fn poll_fd(fd: RawFd, events: i16, timeout: Duration) -> Result<bool> {
    let mut polled = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let milliseconds = i32::try_from(timeout.as_millis())
        .unwrap_or(i32::MAX)
        .max(1);
    let result = unsafe {
        // SAFETY: one initialized pollfd is writable for the duration.
        libc::poll(&raw mut polled, 1, milliseconds)
    };
    if result < 0 {
        return Err(io::Error::last_os_error()).context("wait for desktop service socket");
    }
    if result == 0 {
        return Ok(false);
    }
    if polled.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
        bail!("desktop service socket failed while waiting");
    }
    Ok(true)
}

pub fn call(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    delegated_pid: Option<u32>,
    timeout: Duration,
) -> Result<Vec<u8>> {
    call_inner(path, body, descriptor, delegated_pid, false, timeout, None)
}

fn principal_relay_registration_connection(
    path: &Path,
    timeout: Duration,
) -> Result<ClientConnection> {
    let mut packet = encoded_packet(b"", 0, None, false)?;
    packet[..8].copy_from_slice(PROCESS_WIRE_MAGIC);
    packet[13] = REGISTER_PRINCIPAL_RELAY;
    packet.extend_from_slice(&0_u64.to_le_bytes());
    let connection = open_connection(path, timeout, None)?;
    send_encoded_packet(connection.as_raw_fd(), &packet, None)?;
    Ok(connection)
}

/// Keep alive until helper retirement; dropping shuts down and withdraws the registration.
pub struct PrincipalRelayRegistration {
    _connection: ClientConnection,
}

/// Queues strict empty registration before publishing a bus name so bus activation never depends on
/// a broker loop turn; every later authority-bearing request independently revalidates the retained
/// evidence.
pub fn begin_principal_relay_registration(
    path: &Path,
    timeout: Duration,
) -> Result<PrincipalRelayRegistration> {
    Ok(PrincipalRelayRegistration {
        _connection: principal_relay_registration_connection(path, timeout)?,
    })
}

/// Retains helper executable/process provenance and waits for broker ack; launchers must use this
/// before starting untrusted clients, while activated services use
/// begin_principal_relay_registration so read-only methods need no broker progress.
pub fn register_principal_relay(path: &Path, timeout: Duration) -> Result<bool> {
    let connection = principal_relay_registration_connection(path, timeout)?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        None,
    )?;
    match receive_answer(&connection)?.as_slice() {
        b"registered" => Ok(true),
        b"unverified" => Ok(false),
        _ => bail!("invalid relay provenance registration answer"),
    }
}

/// A relay call carrying the exact process incarnation its trusted transport
/// authenticated. The claim is authority only after the broker verifies the
/// relay executable, owner, execution domain and process liveness.
pub fn call_as_process(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    process: Option<DelegatedProcessIdentity>,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let connection = connect_process_call(path, body, descriptor, process, false, timeout, None)?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        None,
    )?;
    receive_answer(&connection)
}

pub fn call_cancellable_as_process(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    process: Option<DelegatedProcessIdentity>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    let connection = connect_process_call(
        path,
        body,
        descriptor,
        process,
        false,
        timeout,
        Some(cancelled),
    )?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        Some(cancelled),
    )?;
    receive_answer(&connection)
}

/// The active generation's equivalent of `call_as_process`; the broker still
/// requires its exact current kernel peer before trusting delegation.
pub fn call_from_active_desktop_as_process(
    path: &Path,
    body: &[u8],
    process: Option<DelegatedProcessIdentity>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    let connection =
        connect_process_call(path, body, None, process, true, timeout, Some(cancelled))?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        Some(cancelled),
    )?;
    receive_answer(&connection)
}

/// An ordinary bounded call whose answer may contain one file descriptor.
/// Other callers keep rejecting descriptors they did not ask for.
pub fn call_with_descriptor(path: &Path, body: &[u8], timeout: Duration) -> Result<ServiceAnswer> {
    let connection = connect_call(path, body, None, None, false, timeout, None)?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        None,
    )?;
    answer_with_descriptor_on(connection.as_raw_fd())
}

fn retryable_call_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|error| {
        matches!(
            error.kind(),
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
        )
    })
}

fn wait_fd_stoppable(
    fd: RawFd,
    interest: seeddesk_wait::Interest,
    deadline: std::time::Instant,
    stop: &seeddesk_wait::Flag,
) -> Result<()> {
    wait_fd_with_stop(fd, interest, &SERVICE_CALL.until(deadline), stop)
}

fn wait_fd_with_stop(
    fd: RawFd,
    interest: seeddesk_wait::Interest,
    bound: &impl seeddesk_wait::Bound,
    stop: &seeddesk_wait::Flag,
) -> Result<()> {
    if stop.is_raised() {
        bail!("desktop service call was cancelled");
    }
    // SAFETY: the caller owns this descriptor throughout the wait.
    let descriptor = unsafe { BorrowedFd::borrow_raw(fd) };
    match seeddesk_wait::first_readiness(
        &[
            (stop.as_fd(), seeddesk_wait::Interest::Readable),
            (descriptor, interest),
        ],
        bound,
    )? {
        Some((1, _)) if !stop.is_raised() => Ok(()),
        Some(_) => bail!("desktop service call was cancelled"),
        None => bail!("desktop service call timed out"),
    }
}

pub fn call_with_request_and_reply_descriptor(
    path: &Path,
    body: &[u8],
    descriptor: &OwnedFd,
    timeout: Duration,
) -> Result<ServiceAnswer> {
    let connection = connect_call(path, body, Some(descriptor), None, false, timeout, None)?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        None,
    )?;
    answer_with_descriptor_on(connection.as_raw_fd())
}

/// Application relay call whose wait can be withdrawn without retaining a late prompt: cancellation
/// closes the socket to withdraw the request via the broker's normal request-close path, leaving
/// peer/delegated credential handling unchanged.
pub fn call_cancellable(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    delegated_pid: Option<u32>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    call_inner(
        path,
        body,
        descriptor,
        delegated_pid,
        false,
        timeout,
        Some(cancelled),
    )
}

/// Call restricted to the active desktop generation: the wire bit is not authority—the broker
/// authenticates the peer against its owned generation PID and drops impostors before policy sees
/// the bytes. Closing the socket cancels; delegated_pid lets a generation-hosted system service
/// attribute prompts.
pub fn call_from_active_desktop(
    path: &Path,
    body: &[u8],
    delegated_pid: Option<u32>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    call_inner(
        path,
        body,
        None,
        delegated_pid,
        true,
        timeout,
        Some(cancelled),
    )
}

fn call_inner(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    delegated_pid: Option<u32>,
    active_desktop: bool,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<Vec<u8>> {
    let connection = connect_call(
        path,
        body,
        descriptor,
        delegated_pid,
        active_desktop,
        timeout,
        cancelled,
    )?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        cancelled,
    )?;
    receive_answer(&connection)
}

/// Hold one authenticated application-service connection until its caller
/// cancels or the server closes it. Each opaque message remains separately
/// bounded. Idle subscriptions have no timeout and grant no additional access.
pub fn watch(
    path: &Path,
    body: &[u8],
    delegated_pid: Option<u32>,
    cancelled: &AtomicBool,
    receive: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    watch_with_descriptor(path, body, None, delegated_pid, cancelled, receive)
}

/// Descriptor-free subscription woken by socket or sticky stop flag; connect/send share the
/// subscription deadline while idle subscriptions have no timeout. Cancellation wins before
/// opening, adopting replies, or callbacks, and ends the socket itself even if another process
/// inherited an fd alias.
pub fn watch_cancellable(
    path: &Path,
    body: &[u8],
    delegated_pid: Option<u32>,
    stop: &seeddesk_wait::Flag,
    receive: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    if stop.is_raised() {
        bail!("desktop service call was cancelled");
    }
    let packet = encoded_packet(body, 0, delegated_pid, false)?;
    let deadline = SERVICE_CALL.deadline(SUBSCRIPTION_CONNECT_TIMEOUT);
    let connection = open_connection_with_wait(path, |fd| {
        wait_fd_stoppable(fd, seeddesk_wait::Interest::Writable, deadline, stop)
    })?;
    loop {
        wait_fd_stoppable(
            connection.as_raw_fd(),
            seeddesk_wait::Interest::Writable,
            deadline,
            stop,
        )?;
        match send_encoded_packet(connection.as_raw_fd(), &packet, None) {
            Ok(()) => break,
            Err(error) if retryable_call_error(&error) => continue,
            Err(error) => return Err(error),
        }
    }
    receive_watch_cancellable(connection, stop, receive)
}

fn receive_watch_cancellable(
    connection: ClientConnection,
    stop: &seeddesk_wait::Flag,
    mut receive: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    loop {
        wait_fd_with_stop(
            connection.as_raw_fd(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
            stop,
        )?;
        match receive_answer(&connection) {
            Ok(body) => {
                if stop.is_raised() {
                    bail!("desktop service call was cancelled");
                }
                receive(body)?;
            }
            Err(error) if retryable_call_error(&error) => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Watch while transferring one request descriptor into the broker's existing
/// call-owned custody. Replies retain the ordinary descriptor-free contract.
pub fn watch_with_descriptor(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    delegated_pid: Option<u32>,
    cancelled: &AtomicBool,
    receive: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    let connection = connect_call(
        path,
        body,
        descriptor,
        delegated_pid,
        false,
        SUBSCRIPTION_CONNECT_TIMEOUT,
        Some(cancelled),
    )?;
    receive_watch(connection, cancelled, receive)
}

pub fn watch_as_process(
    path: &Path,
    body: &[u8],
    process: Option<DelegatedProcessIdentity>,
    cancelled: &AtomicBool,
    receive: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    watch_with_descriptor_as_process(path, body, None, process, cancelled, receive)
}

pub fn watch_with_descriptor_as_process(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    process: Option<DelegatedProcessIdentity>,
    cancelled: &AtomicBool,
    receive: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    let connection = connect_process_call(
        path,
        body,
        descriptor,
        process,
        false,
        SUBSCRIPTION_CONNECT_TIMEOUT,
        Some(cancelled),
    )?;
    receive_watch(connection, cancelled, receive)
}

fn receive_watch(
    connection: ClientConnection,
    cancelled: &AtomicBool,
    mut receive: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    loop {
        if cancelled.load(Ordering::Acquire) {
            bail!("desktop service subscription cancelled");
        }
        if poll_fd(
            connection.as_raw_fd(),
            libc::POLLIN,
            Duration::from_millis(50),
        )? {
            receive(receive_answer(&connection)?)?;
        }
    }
}

fn connect_process_call(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    process: Option<DelegatedProcessIdentity>,
    active_desktop: bool,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<ClientConnection> {
    let Some(process) = process else {
        return connect_call(
            path,
            body,
            descriptor,
            None,
            active_desktop,
            timeout,
            cancelled,
        );
    };
    let packet = encoded_process_packet(
        body,
        usize::from(descriptor.is_some()),
        process,
        active_desktop,
    )?;
    let connection = open_connection(path, timeout, cancelled)?;
    send_encoded_packet(
        connection.as_raw_fd(),
        &packet,
        descriptor.map(AsRawFd::as_raw_fd),
    )?;
    Ok(connection)
}

fn connect_call(
    path: &Path,
    body: &[u8],
    descriptor: Option<&OwnedFd>,
    delegated_pid: Option<u32>,
    active_desktop: bool,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<ClientConnection> {
    // Include the delegated process's start time so the broker can verify the relay and defeat PID
    // reuse; sandboxed requests require a verified relay, while an already-exited process has only
    // a bare PID which verifies nothing.
    if !active_desktop {
        if let Some(process) = delegated_pid.and_then(running_process) {
            return connect_process_call(
                path,
                body,
                descriptor,
                Some(process),
                false,
                timeout,
                cancelled,
            );
        }
    }
    let connection = open_connection(path, timeout, cancelled)?;
    send_packet(
        connection.as_raw_fd(),
        body,
        descriptor.map(AsRawFd::as_raw_fd),
        delegated_pid,
        active_desktop,
    )?;
    Ok(connection)
}

/// Relays one plain sequenced-packet request for process and forwards replies until either side
/// closes (app close withdraws the call); typed file bundles are replaced with verified read-only
/// views. If refusal returns an answer before broker contact, sends only that answer and ends the
/// call.
pub fn relay_application_call(
    application: OwnedFd,
    broker: &Path,
    process: DelegatedProcessIdentity,
    refusal: impl FnOnce(&[u8]) -> Option<Vec<u8>>,
) -> Result<()> {
    wait_fd_watched(
        application.as_raw_fd(),
        libc::POLLIN,
        SERVICE_REQUEST,
        SERVICE_REQUEST_READ_TIMEOUT,
        None,
    )?;
    let (packet, descriptors) = receive_packet(application.as_raw_fd())?;
    let (body, delegated, _, active_desktop, registration, authority, bus_registration) =
        decode_process_packet(&packet, &descriptors)?;
    if delegated.is_some() || active_desktop || registration || authority || bus_registration {
        bail!("a relayed application request must be one plain request");
    }
    if let Some(answer) = refusal(&body) {
        let answered = answer_call(&application, &answer);
        shutdown_call(&application);
        return answered;
    }
    let bundle = if let Some(socket) = descriptors.first() {
        let prepare = || -> Result<OwnedFd> {
            let body: serde_json::Value = serde_json::from_slice(&body)?;
            anyhow::ensure!(
                body["service"] == "desktop_access"
                    && body["version"] == 1
                    && body["operation"] == "invoke"
                    && body["invoke"]["call"] == "function",
                "unexpected descriptor"
            );
            let files: Vec<crate::window_access::AppCallFile> =
                serde_json::from_value(body["files"].clone())?;
            // descriptor-path: the relay sends views using its own running image
            let sender = std::fs::File::open("/proc/self/exe")?;
            crate::read_only_view::relay_files(socket, &files, &sender, &[])
        };
        match prepare() {
            Ok(socket) => Some(socket),
            Err(_) => {
                let answer = answer_call(&application,br#"{"version":1,"result":"refused","reason":"Cannot pass these files read-only."}"#);
                shutdown_call(&application);
                return answer;
            }
        }
    } else {
        None
    };
    let connection = connect_process_call(
        broker,
        &body,
        bundle.as_ref(),
        Some(process),
        false,
        SUBSCRIPTION_CONNECT_TIMEOUT,
        None,
    )?;
    loop {
        let mut polled = [
            libc::pollfd {
                fd: connection.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: application.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let result = unsafe {
            // SAFETY: two initialized pollfds are writable for the duration.
            libc::poll(polled.as_mut_ptr(), 2, -1)
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("wait for a relayed desktop service call");
        }
        // Application sends nothing after its request; any readability or close ends the call.
        if polled[1].revents != 0 {
            shutdown_call(&application);
            return Ok(());
        }
        if polled[0].revents != 0 {
            let Ok((answer, mut descriptors)) = receive_packet(connection.as_raw_fd()) else {
                shutdown_call(&application);
                return Ok(());
            };
            if descriptors.len() > 1 {
                bail!("a desktop service answer carried more than one descriptor");
            }
            let descriptor = descriptors.pop();
            send_encoded_packet(
                application.as_raw_fd(),
                &answer,
                descriptor.as_ref().map(AsRawFd::as_raw_fd),
            )?;
        }
    }
}

fn running_process(pid: u32) -> Option<DelegatedProcessIdentity> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let start_ticks = crate::session_control::process_start_ticks(&stat).ok()?;
    let process = DelegatedProcessIdentity { pid, start_ticks };
    process.validate().ok()?;
    Some(process)
}

fn open_connection(
    path: &Path,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<ClientConnection> {
    open_connection_with_wait(path, |fd| {
        wait_fd_watched(fd, libc::POLLOUT, SERVICE_CALL, timeout, cancelled)
    })
}

/// Connects to the relay at `path`, and only to a listener of this process's
/// own account.
fn open_connection_with_wait(
    path: &Path,
    mut wait: impl FnMut(RawFd) -> Result<()>,
) -> Result<ClientConnection> {
    let connection = connect_listener(path, &mut wait)?;
    // SAFETY: geteuid has no failure mode.
    refuse_another_account(&connection, unsafe { libc::geteuid() }, listener_account)?;
    Ok(connection)
}

/// Another account's listener would read the request and choose the answer.
fn refuse_another_account(
    connection: &ClientConnection,
    own: u32,
    owner: impl FnOnce(RawFd) -> io::Result<u32>,
) -> Result<()> {
    let owner = owner(connection.as_raw_fd()).context("identify the desktop service's account")?;
    if owner != own {
        bail!("the desktop service socket belongs to another account");
    }
    Ok(())
}

fn connect_listener(
    path: &Path,
    wait: &mut impl FnMut(RawFd) -> Result<()>,
) -> Result<ClientConnection> {
    let connection = ClientConnection {
        socket: seqpacket_socket().context("create desktop service client socket")?,
    };
    set_nonblocking(connection.as_raw_fd()).context("bound desktop service connection")?;
    let (address, length) = sockaddr(path)?;
    let connected = unsafe {
        // SAFETY: `address` is initialized for exactly `length` bytes.
        libc::connect(
            connection.as_raw_fd(),
            (&raw const address).cast::<libc::sockaddr>(),
            length,
        )
    };
    if connected != 0 {
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::EINPROGRESS | libc::EAGAIN)) {
            return Err(error)
                .with_context(|| format!("connect to desktop service at {}", path.display()));
        }
    }
    wait(connection.as_raw_fd())?;
    socket_error(connection.as_raw_fd())
        .with_context(|| format!("finish connection to desktop service at {}", path.display()))?;
    Ok(connection)
}

fn receive_answer(connection: &ClientConnection) -> Result<Vec<u8>> {
    answer_on(connection.as_raw_fd())
}

/// Reads the answer to a call a headless session's harness handed the
/// broker itself, over the far end of the connection it made for it.
#[cfg(any(test, feature = "harness-clock"))]
pub fn harness_answer(connection: &OwnedFd) -> Result<Vec<u8>> {
    answer_on(connection.as_raw_fd())
}

fn answer_on(fd: RawFd) -> Result<Vec<u8>> {
    let answer = answer_with_descriptor_on(fd)?;
    if answer.descriptor.is_some() {
        bail!("desktop service answer unexpectedly carried a descriptor");
    }
    Ok(answer.body)
}

fn answer_with_descriptor_on(fd: RawFd) -> Result<ServiceAnswer> {
    let (packet, mut descriptors) = receive_packet(fd)?;
    let (body, delegated_pid, _, active_desktop, registration, authority, bus_registration) =
        decode_process_packet(&packet, &descriptors)?;
    if delegated_pid.is_some() || active_desktop || registration || authority || bus_registration {
        bail!("desktop service answer unexpectedly stated a caller origin");
    }
    Ok(ServiceAnswer {
        body,
        descriptor: descriptors.pop(),
    })
}

/// Waits for fd readiness up to timeout on watchdog's clock; poll's timeout only bounds a single
/// wait slice, while timeout failure is decided by the watchdog (which never fires under the test
/// harness on starved machines).
fn wait_fd_watched(
    fd: RawFd,
    events: i16,
    watchdog: crate::clock::Watchdog,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<()> {
    wait_fd_until(fd, events, watchdog, watchdog.deadline(timeout), cancelled)
}

fn wait_fd_until(
    fd: RawFd,
    events: i16,
    watchdog: crate::clock::Watchdog,
    deadline: std::time::Instant,
    cancelled: Option<&AtomicBool>,
) -> Result<()> {
    const CANCEL_POLL: Duration = Duration::from_millis(50);
    let Some(cancelled) = cancelled else {
        // Nothing but the peer and the deadline can end this wait, so it is
        // one wait, which the deadline's clock moving also ends early.
        let interest = if events & libc::POLLOUT != 0 {
            seeddesk_wait::Interest::Writable
        } else {
            seeddesk_wait::Interest::Readable
        };
        // SAFETY: the caller's descriptor stays open for this whole call.
        let descriptor = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
        if seeddesk_wait::ready(descriptor, interest, &watchdog.until(deadline))? {
            return Ok(());
        }
        bail!("desktop service call timed out");
    };
    loop {
        if cancelled.load(Ordering::Acquire) {
            bail!("desktop service call was cancelled");
        }
        let remaining = watchdog.remaining(deadline);
        if remaining.is_zero() {
            bail!("desktop service call timed out");
        }
        // Cancellation is a flag no descriptor announces, read again after
        // every slice of the wait.
        if poll_fd(fd, events, remaining.min(CANCEL_POLL))? {
            return Ok(());
        }
    }
}

/// End transport access while retaining the request's ownership record until
/// its policy worker can observe cancellation. This also wakes idle watchers.
pub fn shutdown_call(connection: &OwnedFd) {
    // SAFETY: the owned descriptor remains valid; shutdown does not release it.
    unsafe {
        libc::shutdown(connection.as_raw_fd(), libc::SHUT_RDWR);
    }
}

pub fn connection_closed(connection: &OwnedFd) -> bool {
    let mut byte = 0_u8;
    let result = unsafe {
        // SAFETY: one byte of valid writable storage is offered for a
        // non-consuming probe of this connected socket.
        libc::recv(
            connection.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    if result == 0 {
        return true;
    }
    if result > 0 {
        // Unexpected client bytes (result > 0) are a protocol violation and close the call.
        return true;
    }
    !matches!(
        io::Error::last_os_error().kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

/// Test-only observation of the dedicated relay reader thread's waiting count and requests read;
/// nothing in production branches on these, they only synchronize tests once the reader takes its
/// deadline.
#[cfg(any(test, feature = "harness-clock"))]
pub mod observed {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static WAITING: AtomicUsize = AtomicUsize::new(0);
    static READ: seeddesk_wait::Shared<usize> = seeddesk_wait::Shared::new(0);

    pub(super) struct WaitingForRequest;

    impl WaitingForRequest {
        pub(super) fn begin() -> Self {
            WAITING.fetch_add(1, Ordering::SeqCst);
            Self
        }
    }

    impl Drop for WaitingForRequest {
        fn drop(&mut self) {
            WAITING.fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub(super) fn request_read() {
        READ.update(|read| *read += 1);
    }

    pub fn waiting_for_requests() -> usize {
        WAITING.load(Ordering::SeqCst)
    }

    pub fn requests_read() -> usize {
        *READ.lock()
    }

    pub fn await_requests_read(count: usize, bound: &impl seeddesk_wait::Bound) -> bool {
        READ.wait_until(bound, |read| *read >= count).is_some()
    }
}

#[cfg(any(test, feature = "harness-clock"))]
pub struct WithheldCall {
    connection: ClientConnection,
}

#[cfg(any(test, feature = "harness-clock"))]
impl WithheldCall {
    pub fn connect(path: &Path) -> Result<Self> {
        Ok(Self {
            connection: open_connection(path, Duration::from_secs(20), None)?,
        })
    }

    pub fn send(&self, body: &[u8]) -> Result<()> {
        send_packet(self.connection.as_raw_fd(), body, None, None, false)
    }

    pub fn readable(&self) -> Result<bool> {
        poll_fd(self.connection.as_raw_fd(), libc::POLLIN, Duration::ZERO)
    }

    pub fn closed(&self) -> bool {
        connection_closed(&self.connection.socket)
    }

    pub fn receive(&self) -> Result<Vec<u8>> {
        receive_answer(&self.connection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::fd::IntoRawFd, thread};

    struct ServiceListener {
        listener: OwnedFd,
        uid: u32,
    }

    impl ServiceListener {
        #[track_caller]
        fn accept(&self) -> IncomingServiceCall {
            accept_call(&self.listener, self.uid).expect("accept call")
        }
    }

    struct ServiceFixture {
        listener: Option<ServiceListener>,
        path: PathBuf,
        uid: u32,
        directory: tempfile::TempDir,
    }

    impl ServiceFixture {
        #[track_caller]
        fn bind(name: &str) -> Self {
            let directory = tempfile::tempdir().expect("service socket directory");
            Self::in_dir(directory, name)
        }

        #[track_caller]
        fn bind_clocked(name: &str) -> (Self, &'static crate::clock::harness::HarnessClock) {
            let directory = tempfile::tempdir().expect("service socket directory");
            let clock = crate::clock::harness::HarnessClock::install(directory.path());
            (Self::in_dir(directory, name), clock)
        }

        #[track_caller]
        fn in_dir(directory: tempfile::TempDir, name: &str) -> Self {
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))
                .expect("private service directory");
            let path = directory.path().join(name);
            // SAFETY: getuid reads only this process's account identity.
            let uid = unsafe { libc::getuid() };
            let listener = bind_listener(&path, uid).expect("bind listener");
            Self {
                listener: Some(ServiceListener { listener, uid }),
                path,
                uid,
                directory,
            }
        }

        #[track_caller]
        fn accept(&self) -> IncomingServiceCall {
            self.listener
                .as_ref()
                .expect("listener still held")
                .accept()
        }

        #[track_caller]
        fn take_listener(&mut self) -> ServiceListener {
            self.listener.take().expect("listener not yet taken")
        }
    }

    #[track_caller]
    fn connect_plain(path: &Path, body: &[u8], timeout: Duration) -> ClientConnection {
        connect_call(path, body, None, None, false, timeout, None).unwrap()
    }

    #[track_caller]
    fn assert_cancelled<T>(result: Result<T>) {
        assert_eq!(
            result
                .err()
                .expect("expected cancelled desktop service call")
                .to_string(),
            "desktop service call was cancelled"
        );
    }

    #[test]
    fn a_sticky_stop_wins_over_readable_writable_and_unopened_connections() {
        use std::os::unix::net::UnixStream;
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        sender.write_all(b"ready").unwrap();
        let stop = seeddesk_wait::Flag::new().unwrap();
        let deadline = SERVICE_CALL.deadline(Duration::from_secs(5));
        let interests = [
            seeddesk_wait::Interest::Readable,
            seeddesk_wait::Interest::Writable,
        ];
        for interest in interests {
            wait_fd_stoppable(receiver.as_raw_fd(), interest, deadline, &stop).unwrap();
        }
        stop.raise();
        for interest in interests {
            assert_cancelled(wait_fd_stoppable(
                receiver.as_raw_fd(),
                interest,
                deadline,
                &stop,
            ));
        }
    }

    /// The relay is the account's runtime-directory file and nothing else:
    /// with nothing listening there, a client has no other name to try, so a
    /// sandbox that hides the directory cannot reach the desktop at all.
    #[test]
    fn the_relay_is_only_the_accounts_runtime_directory_file() {
        assert_eq!(
            socket_path(1000),
            Path::new("/run/user/1000/seeddesk-desktop-service")
        );
        let directory = tempfile::tempdir().expect("service socket directory");
        let missing = open_connection(
            &directory.path().join("nothing-listens-here"),
            Duration::from_secs(1),
            None,
        )
        .err()
        .expect("nothing listens at a missing file");
        assert_eq!(
            missing
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error),
            Some(libc::ENOENT),
            "{missing:#}"
        );
    }

    /// A relay file something still answers on stays: a second broker of the
    /// account fails to start rather than taking the first one's callers. A
    /// file whose listener has gone is replaced.
    #[test]
    fn a_relay_file_is_replaced_only_once_its_listener_has_gone() {
        let mut fixture = ServiceFixture::bind("desktop-service-test");
        let refused =
            bind_listener(&fixture.path, fixture.uid).expect_err("a live listener keeps its file");
        assert!(
            format!("{refused:#}").contains("already listening"),
            "{refused:#}"
        );
        drop(fixture.take_listener());
        bind_listener(&fixture.path, fixture.uid)
            .expect("a file whose listener has gone is replaced");
    }

    #[test]
    fn a_client_refuses_a_relay_another_account_listens_on() {
        let connection = ClientConnection {
            socket: seqpacket_socket().expect("client socket"),
        };
        refuse_another_account(&connection, 1000, |_| Ok(1000)).expect("its own account");
        let refused =
            refuse_another_account(&connection, 1000, |_| Ok(1001)).expect_err("another account");
        assert_eq!(
            refused.to_string(),
            "the desktop service socket belongs to another account"
        );
    }

    #[test]
    fn one_packet_keeps_its_descriptor_and_answer_together() {
        // Name stays outside X11 socket guard's compact address-length window to avoid hitting an
        // enclosing gate's listener.
        let mut fixture = ServiceFixture::bind("desktop-service-test");
        let listener = fixture.take_listener();
        let served = thread::spawn(move || {
            let incoming = listener.accept();
            assert_eq!(incoming.body, b"capture");
            assert_eq!(incoming.delegated_pid, Some(4242));
            let mut file = std::fs::File::from(incoming.descriptor.expect("one descriptor"));
            file.write_all(b"pixels").expect("write descriptor");
            answer_call(&incoming.connection, b"accepted").expect("answer call");
        });
        let file = tempfile::tempfile().expect("destination");
        let descriptor = unsafe {
            // SAFETY: into_raw_fd transfers the tempfile's one owned reference.
            OwnedFd::from_raw_fd(file.into_raw_fd())
        };
        assert_eq!(
            call(
                &fixture.path,
                b"capture",
                Some(&descriptor),
                Some(4242),
                Duration::from_secs(2),
            )
            .unwrap(),
            b"accepted"
        );
        served.join().unwrap();
        let file = std::fs::File::from(descriptor);
        assert_eq!(
            // descriptor-path: in-process the test reads the descriptor it received
            fs::read(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap(),
            b"pixels"
        );
    }

    #[test]
    fn cancelling_a_normal_helper_wait_closes_its_exact_connection() {
        seeddesk_test_seal::seal_test!();
        use std::sync::Arc;
        let (fixture, _clock) = ServiceFixture::bind_clocked("desktop-cancellable-service-test");
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "a connected helper cancellation",
            Duration::from_secs(30),
        );
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        let path = fixture.path.clone();
        let client = thread::spawn(move || {
            call_cancellable(
                &path,
                b"fixture",
                None,
                Some(4242),
                Duration::from_secs(5),
                &cancel,
            )
        });
        let incoming = fixture.accept();
        cancelled.store(true, Ordering::Release);
        assert_cancelled(client.join().unwrap());
        assert!(!incoming.active_desktop);
        assert_eq!(incoming.body, b"fixture");
        assert_eq!(incoming.delegated_pid, Some(4242));
        assert!(connection_closed(&incoming.connection));
    }

    #[test]
    fn ending_a_call_shuts_down_inherited_references_without_closing_another_call() {
        let fixture = ServiceFixture::bind("desktop-inherited-service-test");
        let first = connect_plain(&fixture.path, b"first", Duration::from_secs(2));
        let first_peer = fixture.accept().connection;
        let second = connect_plain(&fixture.path, b"second", Duration::from_secs(2));
        let second_peer = fixture.accept().connection;
        // A duplicate retains the same open-file description as a fork,
        // without depending on another process being scheduled at an instant.
        let inherited = first.socket.try_clone().unwrap();
        assert!(!connection_closed(&first_peer));
        assert!(!connection_closed(&second_peer));
        drop(first);
        assert!(connection_closed(&first_peer));
        assert!(!connection_closed(&second_peer));
        answer_call(&second_peer, b"still connected").unwrap();
        assert_eq!(receive_answer(&second).unwrap(), b"still connected");
        drop(inherited);
    }

    #[test]
    fn a_flag_cancels_an_idle_subscription_without_a_peer_reply() {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "an idle subscription's stop flag",
            Duration::from_secs(30),
        );
        use std::sync::Arc;
        let (fixture, _clock) = ServiceFixture::bind_clocked("flag-idle-watch");
        let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
        let worker_stop = stop.clone();
        let path = fixture.path.clone();
        let worker = seeddesk_wait::spawn(thread::Builder::new(), move || {
            watch_cancellable(&path, b"watch", Some(4242), &worker_stop, |_| {
                panic!("an idle peer supplied no callback body")
            })
        })
        .unwrap();
        // Acquiring the complete request makes this independent of thread
        // order. The server deliberately keeps the socket open and silent.
        let incoming = fixture.accept();
        stop.raise();
        let result = worker.join().unwrap();
        assert_eq!(incoming.body, b"watch");
        assert_eq!(incoming.delegated_pid, Some(4242));
        assert!(!incoming.active_desktop);
        assert!(incoming.descriptor.is_none());
        assert_cancelled(result);
        assert!(connection_closed(&incoming.connection));
    }

    #[test]
    fn subscription_stop_rejects_late_callbacks_and_ends_inherited_socket_aliases() {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "a subscription's late queued reply after stop",
            Duration::from_secs(30),
        );
        let (fixture, _clock) = ServiceFixture::bind_clocked("flag-late-watch");
        let connection = connect_plain(&fixture.path, b"watch", SUBSCRIPTION_CONNECT_TIMEOUT);
        let incoming = fixture.accept();
        let inherited = connection.socket.try_clone().unwrap();
        answer_call(&incoming.connection, b"first").unwrap();
        answer_call(&incoming.connection, b"late").unwrap();
        let stop = seeddesk_wait::Flag::new().unwrap();
        let mut delivered = Vec::new();
        let result = receive_watch_cancellable(connection, &stop, |body| {
            delivered.push(body);
            stop.raise();
            Ok(())
        });
        assert_cancelled(result);
        assert_eq!(delivered, [b"first".to_vec()]);
        assert!(connection_closed(&incoming.connection));
        // A sticky stop also wins before path lookup or any new connection.
        assert_cancelled(watch_cancellable(
            Path::new(""),
            b"watch",
            None,
            &stop,
            |_| panic!("a stopped watch must not adopt a reply"),
        ));
        drop(inherited);
    }

    fn sequenced_pair() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: socketpair writes two new descriptors into the array.
        let result = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        assert_eq!(result, 0);
        // SAFETY: both descriptors were just created and are owned here.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn a_relayed_request_reaches_the_desktop_for_its_program_and_every_answer_returns() {
        let fixture = ServiceFixture::bind("desktop-service-relay-test");
        let program_process = running_process(std::process::id()).unwrap();
        let (program, relay) = sequenced_pair();
        let path = fixture.path.clone();
        let relayed =
            thread::spawn(move || relay_application_call(relay, &path, program_process, |_| None));
        send_encoded_packet(
            program.as_raw_fd(),
            &encoded_packet(b"follow", 0, None, false).unwrap(),
            None,
        )
        .unwrap();
        let incoming = fixture.accept();
        assert_eq!(incoming.body, b"follow");
        assert_eq!(incoming.delegated_process, Some(program_process));
        assert_eq!(incoming.peer_pid, std::process::id());
        answer_call(&incoming.connection, b"first").unwrap();
        answer_call(&incoming.connection, b"second").unwrap();
        assert_eq!(answer_on(program.as_raw_fd()).unwrap(), b"first");
        assert_eq!(answer_on(program.as_raw_fd()).unwrap(), b"second");
        drop(program);
        relayed.join().unwrap().unwrap();
        assert!(connection_closed(&incoming.connection));
    }

    #[test]
    fn a_relay_carries_only_a_plain_request() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("never-reached");
        let program_process = running_process(std::process::id()).unwrap();
        for packet in [
            encoded_packet(b"claims another", 0, Some(1), false).unwrap(),
            encoded_packet(b"claims the desktop", 0, None, true).unwrap(),
        ] {
            let (program, relay) = sequenced_pair();
            send_encoded_packet(program.as_raw_fd(), &packet, None).unwrap();
            assert!(relay_application_call(relay, &path, program_process, |_| None).is_err());
        }
    }

    #[test]
    fn a_relay_refusal_answers_the_program_and_reaches_no_broker() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("never-reached");
        let program_process = running_process(std::process::id()).unwrap();
        let (program, relay) = sequenced_pair();
        send_encoded_packet(
            program.as_raw_fd(),
            &encoded_packet(b"not offered", 0, None, false).unwrap(),
            None,
        )
        .unwrap();
        let mut judged = Vec::new();
        relay_application_call(relay, &path, program_process, |body| {
            judged.extend_from_slice(body);
            Some(b"refused".to_vec())
        })
        .unwrap();
        assert_eq!(judged, b"not offered");
        assert_eq!(answer_on(program.as_raw_fd()).unwrap(), b"refused");
        // The relay ends the call after its one answer; nothing listens at
        // `path`, so no connection to the desktop was ever made.
        assert!(answer_on(program.as_raw_fd()).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn a_subscription_receives_ordered_messages_and_cancels_its_original_socket() {
        let mut fixture = ServiceFixture::bind("desktop-service-watch-test");
        let listener = fixture.take_listener();
        let served = thread::spawn(move || {
            let incoming = listener.accept();
            assert_eq!(incoming.body, b"watch");
            assert_eq!(incoming.delegated_pid, Some(4242));
            answer_call(&incoming.connection, b"first").unwrap();
            answer_call(&incoming.connection, b"second").unwrap();
            // The watcher's cancellation closes its socket, which is the end
            // of file this side reads.
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
            assert!(seeddesk_wait::ready(
                &incoming.connection,
                seeddesk_wait::Interest::Readable,
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            )
            .unwrap());
            assert!(connection_closed(&incoming.connection));
        });
        let cancelled = AtomicBool::new(false);
        let mut messages = Vec::new();
        let result = watch(&fixture.path, b"watch", Some(4242), &cancelled, |message| {
            messages.push(message);
            if messages.len() == 2 {
                cancelled.store(true, Ordering::Release);
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(messages, vec![b"first".to_vec(), b"second".to_vec()]);
        served.join().unwrap();
    }

    #[test]
    fn shutting_down_a_retained_request_wakes_its_idle_subscription() {
        seeddesk_test_seal::seal_test!();
        let (mut fixture, _clock) = ServiceFixture::bind_clocked("desktop-service-shutdown-test");
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "a retained subscription shutdown",
            Duration::from_secs(30),
        );
        let listener = fixture.take_listener();
        let served = thread::spawn(move || {
            let incoming = listener.accept();
            answer_call(&incoming.connection, b"active").unwrap();
            shutdown_call(&incoming.connection);
            // Ownership remains in the JoinHandle until watch observes EOF.
            incoming
        });
        let mut messages = Vec::new();
        let outcome = watch(
            &fixture.path,
            b"watch",
            None,
            &AtomicBool::new(false),
            |message| {
                messages.push(message);
                Ok(())
            },
        );
        let incoming = served.join().unwrap();
        assert!(outcome.is_err());
        assert_eq!(messages, vec![b"active".to_vec()]);
        assert!(connection_closed(&incoming.connection));
    }

    /// Must match seeddesk-app-commons's `the_packet_boundary_is_the_relays_exact_bytes`; update
    /// both together.
    #[test]
    fn a_plain_packet_is_the_exact_bytes_the_app_crate_pins() {
        let mut expected = b"SDSVC002".to_vec();
        expected.extend_from_slice(&[2, 0, 0, 0]);
        expected.extend_from_slice(&[0; 12]);
        expected.extend_from_slice(b"{}");
        assert_eq!(encoded_packet(b"{}", 0, None, false).unwrap(), expected);
        assert_eq!(
            decode_packet(&expected, &[]).unwrap(),
            (b"{}".to_vec(), None, false)
        );

        let largest = vec![b'x'; MAX_DESKTOP_SERVICE_MESSAGE_BYTES];
        assert_eq!(MAX_DESKTOP_SERVICE_MESSAGE_BYTES, 64 * 1024);
        let packet = encoded_packet(&largest, 0, None, false).unwrap();
        assert_eq!(
            packet.len(),
            HEADER_BYTES + MAX_DESKTOP_SERVICE_MESSAGE_BYTES
        );
        assert_eq!(decode_packet(&packet, &[]).unwrap().0, largest);
        assert!(encoded_packet(
            &vec![b'x'; MAX_DESKTOP_SERVICE_MESSAGE_BYTES + 1],
            0,
            None,
            false
        )
        .is_err());
        let mut too_long = packet;
        too_long[8..12].copy_from_slice(
            &u32::try_from(MAX_DESKTOP_SERVICE_MESSAGE_BYTES + 1)
                .unwrap()
                .to_le_bytes(),
        );
        too_long.push(b'x');
        assert!(decode_packet(&too_long, &[]).is_err());
    }

    #[test]
    fn malformed_lengths_and_descriptor_counts_are_refused() {
        let mut packet = encoded_packet(b"ok", 0, None, false).unwrap();
        packet[8..12].copy_from_slice(&999_u32.to_le_bytes());
        assert!(decode_packet(&packet, &[]).is_err());
        let descriptor = seqpacket_socket().unwrap();
        let packet = encoded_packet(b"ok", 1, None, false).unwrap();
        assert!(decode_packet(&packet, &[]).is_err());
        assert!(decode_packet(&packet, &[descriptor]).is_ok());

        let mut packet = encoded_packet(b"ok", 0, Some(99), false).unwrap();
        assert_eq!(
            decode_packet(&packet, &[]).unwrap(),
            (b"ok".to_vec(), Some(99), false)
        );
        packet[13] = 0;
        assert!(decode_packet(&packet, &[]).is_err());
        for (offset, value) in [(13, 0x80), (20, 1)] {
            let mut packet = encoded_packet(b"ok", 0, None, false).unwrap();
            packet[offset] = value;
            assert!(decode_packet(&packet, &[]).is_err());
        }

        let packet = encoded_packet(b"ready", 0, Some(7), true).unwrap();
        assert_eq!(
            decode_packet(&packet, &[]).unwrap(),
            (b"ready".to_vec(), Some(7), true)
        );
    }

    #[test]
    fn process_attestation_is_versioned_and_legacy_packets_have_no_birth() {
        let process = DelegatedProcessIdentity {
            pid: 42,
            start_ticks: 987654321,
        };
        let packet = encoded_process_packet(b"body", 0, process, false).unwrap();
        assert_eq!(&packet[..8], b"SDSVC003");
        assert_eq!(
            decode_process_packet(&packet, &[]).unwrap(),
            (
                b"body".to_vec(),
                Some(42),
                Some(process),
                false,
                false,
                false,
                false
            )
        );
        let legacy = encoded_packet(b"body", 0, Some(42), false).unwrap();
        assert_eq!(
            decode_process_packet(&legacy, &[]).unwrap(),
            (b"body".to_vec(), Some(42), None, false, false, false, false)
        );
        let plain = encoded_packet(b"body", 0, None, false).unwrap();
        assert_eq!(
            decode_process_packet(&plain, &[]).unwrap(),
            (b"body".to_vec(), None, None, false, false, false, false)
        );
        let corruptions: [fn(&mut Vec<u8>); 4] = [
            |p| p[24..32].fill(0),
            |p| {
                p[13] = 0;
                p[16..20].fill(0);
            },
            |p| p[..8].copy_from_slice(WIRE_MAGIC),
            |p| p[..8].copy_from_slice(b"SDSVC004"),
        ];
        for corrupt in corruptions {
            let mut changed = packet.clone();
            corrupt(&mut changed);
            assert!(decode_process_packet(&changed, &[]).is_err());
        }
        for length in 0..PROCESS_HEADER_BYTES {
            assert!(decode_process_packet(&packet[..length], &[]).is_err());
        }
        for process in [
            DelegatedProcessIdentity {
                pid: 0,
                start_ticks: 1,
            },
            DelegatedProcessIdentity {
                pid: 1,
                start_ticks: 0,
            },
        ] {
            assert!(encoded_process_packet(b"body", 0, process, false).is_err());
        }
    }

    #[test]
    fn one_packet_keeps_request_descriptor_and_exact_process_birth_together() {
        use std::os::unix::fs::MetadataExt;
        let fixture = ServiceFixture::bind("desktop-process-descriptor-test");
        let file = tempfile::tempfile().unwrap();
        let expected = file.metadata().unwrap();
        let descriptor = OwnedFd::from(file);
        let subject = DelegatedProcessIdentity {
            pid: 4242,
            start_ticks: 777,
        };
        // The client sends one complete packet before the synchronous accept;
        // no worker schedule or clock advance determines the assertion.
        let client = connect_process_call(
            &fixture.path,
            b"watch",
            Some(&descriptor),
            Some(subject),
            false,
            Duration::from_secs(5),
            None,
        )
        .unwrap();
        let incoming = fixture.accept();
        assert_eq!(incoming.body, b"watch");
        assert_eq!(incoming.delegated_pid, Some(subject.pid));
        assert_eq!(incoming.delegated_process, Some(subject));
        assert!(!incoming.register_principal_relay);
        let received = fs::File::from(incoming.descriptor.unwrap())
            .metadata()
            .unwrap();
        assert_eq!(
            (received.dev(), received.ino()),
            (expected.dev(), expected.ino())
        );
        answer_call(&incoming.connection, b"ready").unwrap();
        assert_eq!(receive_answer(&client).unwrap(), b"ready");
    }

    #[test]
    fn relay_registration_is_empty_unambiguous_and_never_an_ordinary_reply() {
        let mut packet = encoded_packet(b"", 0, None, false).unwrap();
        packet[..8].copy_from_slice(PROCESS_WIRE_MAGIC);
        packet[13] = REGISTER_PRINCIPAL_RELAY;
        packet.extend_from_slice(&0_u64.to_le_bytes());
        assert_eq!(
            decode_process_packet(&packet, &[]).unwrap(),
            (vec![], None, None, false, true, false, false)
        );
        let corruptions: [fn(&mut Vec<u8>); 4] = [
            |p| p[24] = 1,
            |p| p[13] |= ACTIVE_DESKTOP_ORIGIN,
            |p| {
                p[8..12].copy_from_slice(&1_u32.to_le_bytes());
                p.push(b'x');
            },
            |p| {
                p[..8].copy_from_slice(WIRE_MAGIC);
                p.truncate(HEADER_BYTES);
            },
        ];
        for corrupt in corruptions {
            let mut changed = packet.clone();
            corrupt(&mut changed);
            assert!(decode_process_packet(&changed, &[]).is_err());
        }
        let fixture = ServiceFixture::bind("desktop-relay-registration-test");
        let client = connect_plain(&fixture.path, b"request", Duration::from_secs(5));
        let incoming = fixture.accept();
        send_encoded_packet(incoming.connection.as_raw_fd(), &packet, None).unwrap();
        assert!(answer_with_descriptor_on(client.as_raw_fd()).is_err());
    }

    #[test]
    fn relay_registration_can_be_queued_before_any_broker_turn_and_ends_all_copies() {
        let fixture = ServiceFixture::bind("queued-relay-registration");
        // No broker thread exists: an acknowledgement wait here would hang.
        let registration =
            begin_principal_relay_registration(&fixture.path, Duration::from_secs(5)).unwrap();
        let copy = registration._connection.socket.try_clone().unwrap();
        let incoming = fixture.accept();
        assert!(incoming.register_principal_relay);
        assert!(incoming.body.is_empty());
        assert!(incoming.descriptor.is_none());
        assert!(incoming.delegated_process.is_none());
        assert!(!incoming.active_desktop);
        assert!(!connection_closed(&incoming.connection));
        drop(registration);
        assert!(connection_closed(&incoming.connection));
        assert!(copy.as_raw_fd() >= 0);
    }

    #[test]
    fn a_reply_descriptor_pins_its_file_and_plain_calls_refuse_it() {
        use std::io::Read;
        let mut fixture = ServiceFixture::bind("service");
        let payload = fixture.directory.path().join("application");
        seeddesk_atomic_file::write(&payload, b"installed payload").unwrap();
        let descriptor: OwnedFd = fs::File::open(&payload).unwrap().into();
        fs::rename(&payload, fixture.directory.path().join("retired")).unwrap();
        seeddesk_atomic_file::write(&payload, b"replacement").unwrap();
        let listener = fixture.take_listener();
        let served = std::thread::spawn(move || {
            for _ in 0..2 {
                let incoming = listener.accept();
                answer_call_with_descriptor(&incoming.connection, b"ready", &descriptor).unwrap();
            }
        });
        let answer =
            call_with_descriptor(&fixture.path, b"payload", Duration::from_secs(5)).unwrap();
        assert_eq!(answer.body, b"ready");
        let mut file = fs::File::from(answer.descriptor.unwrap());
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"installed payload");
        assert!(call(&fixture.path, b"plain", None, None, Duration::from_secs(5)).is_err());
        served.join().unwrap();
    }
}

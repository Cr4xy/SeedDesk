//! Client of the package-owned cgroup/network component. It supplies names,
//! O_PATH group handles and read-only maps; it never accepts a path or program.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::Path,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(1);
const COUNTERS: u8 = 22;
const GENERATION: u8 = 24;
const ADOPT: u8 = 25;

/// Called once before any broker child is started. Native generations and
/// desktop helpers inherit the broker's group; app launches use the spawner's
/// explicit destinations. Older services and refusals never prevent login.
pub fn prepare_generation() {
    // The installed component starts the broker in its desktop group in the
    // login's delegated part already; root has nothing to move.
    if std::fs::read_to_string("/proc/self/cgroup")
        .is_ok_and(|groups| in_delegated_generation_group(&groups))
    {
        return;
    }
    prepare_generation_with(
        || {
            let mut stream = request(GENERATION, &[])?;
            response(&mut stream, 0)?;
            Ok(())
        },
        |error| {
            tracing::warn!(
                event = "desktop_generation_group_unavailable",
                %error,
                "the desktop starts normally; its separate CPU pressure watch could not be confirmed"
            );
        },
    );
}

fn in_delegated_generation_group(groups: &str) -> bool {
    groups
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .is_some_and(|group| group.trim_end().ends_with("/seeddesk/seeddesk-generation"))
}

fn prepare_generation_with(join: impl FnOnce() -> io::Result<()>, warn: impl FnOnce(io::Error)) {
    if let Err(error) = join() {
        warn(error);
    }
}

/// Selects the service route permanently when installed; failed requests never fall back.
pub fn installed() -> bool {
    Path::new(crate::locations::NETWORK_SERVICE_INSTALLED_MARKER).exists()
}

pub struct Counters {
    pub map: OwnedFd,
    pub service: OwnedFd,
    pub machine: bool,
}

impl Counters {
    pub fn alive(&self) -> io::Result<()> {
        let mut descriptor = libc::pollfd {
            fd: self.service.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // A pidfd observes service death without a pathname or reused PID.
        let result = unsafe { libc::poll(&mut descriptor, 1, 0) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else if result != 0 {
            Err(io::Error::other("fixed network counter service ended"))
        } else {
            Ok(())
        }
    }
}

fn request(code: u8, descriptors: &[RawFd]) -> io::Result<UnixStream> {
    let mut stream = crate::unix_socket::connect_with_timeout(
        Path::new(crate::locations::NETWORK_SERVICE_SOCKET_PATH),
        TIMEOUT,
    )?;
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&credentials) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(credentials).cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize != std::mem::size_of_val(&credentials)
        || !crate::owner_is_immutable_root(credentials.uid)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "network service is not immutable root",
        ));
    }
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut bytes = [0_u8; 20];
    bytes[..4].copy_from_slice(b"SDV1");
    bytes[4] = code;
    if descriptors.is_empty() {
        stream.write_all(&bytes)?;
    } else {
        if descriptors.len() != 1 {
            return Err(io::Error::other("invalid network request descriptors"));
        }
        let mut vector = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        let mut control = [0_usize; 8];
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut vector;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen =
            unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        // The aligned control buffer holds the one owned group descriptor.
        let written = unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as usize;
            std::ptr::write(libc::CMSG_DATA(header).cast::<RawFd>(), descriptors[0]);
            libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL)
        };
        if written <= 0 {
            return Err(io::Error::last_os_error());
        }
        let written = usize::try_from(written)
            .map_err(|_| io::Error::other("invalid network request length"))?;
        stream.write_all(&bytes[written..])?;
    }
    Ok(stream)
}

fn response(stream: &mut UnixStream, expected: usize) -> io::Result<Vec<OwnedFd>> {
    let mut outcome = [0_u8; 1];
    let mut vector = libc::iovec {
        iov_base: outcome.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut control = [0_usize; 16];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    let received =
        unsafe { libc::recvmsg(stream.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut descriptors = Vec::new();
    let mut malformed = false;
    let mut header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    while !header.is_null() {
        // recvmsg constructs complete headers inside the bounded control area.
        let current = unsafe { &*header };
        let fixed = unsafe { libc::CMSG_LEN(0) } as usize;
        if current.cmsg_level == libc::SOL_SOCKET
            && current.cmsg_type == libc::SCM_RIGHTS
            && current.cmsg_len >= fixed
        {
            let length = current.cmsg_len - fixed;
            malformed |= !length.is_multiple_of(std::mem::size_of::<RawFd>());
            for index in 0..length / std::mem::size_of::<RawFd>() {
                let fd = unsafe {
                    std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<RawFd>().add(index))
                };
                // Every delivered fd becomes owned before any refusal.
                descriptors.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
        } else {
            malformed = true;
        }
        header = unsafe { libc::CMSG_NXTHDR(&message, header) };
    }
    if received != 1
        || malformed
        || message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0
        || outcome[0] != 1
        || descriptors.len() != expected
    {
        return Err(io::Error::other(
            "fixed cgroup/network operation refused or returned an invalid response",
        ));
    }
    Ok(descriptors)
}

/// Ask the installed service to count an account-made launch group in the
/// login's delegated part. It attaches counters only when it counts per
/// launch; machine-wide counters see the group by its cgroup identity.
pub fn adopt_group(group: &OwnedFd) -> io::Result<()> {
    let mut stream = request(ADOPT, &[group.as_raw_fd()])?;
    response(&mut stream, 0)?;
    let mut identity = [0_u8; 8];
    stream.read_exact(&mut identity)?;
    if u64::from_le_bytes(identity) != File::from(group.try_clone()?).metadata()?.ino() {
        return Err(io::Error::other(
            "fixed service adopted another launch group",
        ));
    }
    Ok(())
}

pub fn counters() -> io::Result<Counters> {
    let mut stream = request(COUNTERS, &[])?;
    let mut descriptors = response(&mut stream, 2)?;
    let service = descriptors.remove(1);
    let map = descriptors.remove(0);
    let mut mode = [0_u8; 1];
    stream.read_exact(&mut mode)?;
    let flags = unsafe { libc::fcntl(map.as_raw_fd(), libc::F_GETFL) };
    // descriptor-path: in-process reads what this process's own received descriptor names
    let identity = fs::read_link(format!("/proc/self/fd/{}", service.as_raw_fd()))?;
    if !matches!(mode[0], 1 | 2)
        || flags < 0
        || flags & libc::O_ACCMODE != libc::O_RDONLY
        || identity != Path::new("anon_inode:[pidfd]")
    {
        return Err(io::Error::other(
            "fixed service returned an invalid counter descriptor",
        ));
    }
    Ok(Counters {
        map,
        service,
        machine: mode[0] == 1,
    })
}

/// At most one request runs off the compositor thread. The owner polls once
/// per maintenance tick and starts another attempt no more than every five
/// seconds while the installed component is unavailable.
pub struct Reconnect {
    receiver: std::sync::mpsc::Receiver<io::Result<Counters>>,
}

impl Reconnect {
    pub fn start() -> io::Result<Self> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("network-counter-connect".into())
            .spawn(move || {
                let _ = sender.send(counters());
            })?;
        Ok(Self { receiver })
    }

    pub fn poll(&self) -> Option<io::Result<Counters>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("network counter reconnect ended")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_group_failure_warns_once_and_never_refuses_startup() {
        use std::cell::Cell;
        for failure in [io::ErrorKind::Unsupported, io::ErrorKind::PermissionDenied] {
            let attempts = Cell::new(0);
            let warnings = Cell::new(0);
            prepare_generation_with(
                || {
                    attempts.set(attempts.get() + 1);
                    Err(io::Error::new(failure, "older or refusing service"))
                },
                |error| {
                    assert_eq!(error.kind(), failure);
                    warnings.set(warnings.get() + 1);
                },
            );
            assert_eq!((attempts.get(), warnings.get()), (1, 1));
        }
        prepare_generation_with(|| Ok(()), |_| panic!("successful grouping warned"));
    }

    #[test]
    fn a_broker_born_in_its_delegated_desktop_group_asks_root_for_no_move() {
        let scope = "/user.slice/user-1000.slice/session-7.scope";
        assert!(in_delegated_generation_group(&format!(
            "0::{scope}/seeddesk/seeddesk-generation\n"
        )));
        for group in [
            scope.to_owned(),
            format!("{scope}/seeddesk-generation"),
            format!("{scope}/seeddesk"),
            format!("{scope}/seeddesk/seeddesk-generation/child"),
        ] {
            assert!(
                !in_delegated_generation_group(&format!("0::{group}\n")),
                "{group}"
            );
        }
        assert!(!in_delegated_generation_group(
            "1:name=systemd:/x/seeddesk/seeddesk-generation\n"
        ));
    }

    #[test]
    fn refused_ancillary_response_closes_all_delivered_descriptors() {
        let (mut client, server) = UnixStream::pair().expect("socket fixture");
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        let reader = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
        let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
        let mut byte = [1_u8];
        let mut vector = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let mut control = [0_usize; 8];
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut vector;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = unsafe { libc::CMSG_SPACE(8) } as usize;
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(8) as usize;
            let data = libc::CMSG_DATA(header).cast::<RawFd>();
            data.write(writer.as_raw_fd());
            data.add(1).write(writer.as_raw_fd());
            assert_eq!(
                libc::sendmsg(server.as_raw_fd(), &message, libc::MSG_NOSIGNAL),
                1
            );
        }
        assert!(response(&mut client, 1).is_err());
        drop(writer);
        // EOF proves neither duplicate survived the refusal. No process-wide
        // fd count, timing or thread schedule can influence this assertion.
        assert_eq!(
            unsafe { libc::read(reader.as_raw_fd(), byte.as_mut_ptr().cast(), 1) },
            0
        );
    }
}

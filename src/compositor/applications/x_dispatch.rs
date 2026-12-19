//! The session's `:0`.
//!
//! Every application of a SeedDesk session is told `DISPLAY=:0`, and some
//! programs say `:0` themselves whatever they are told. The session runs one
//! X server per launch, so `:0` cannot be any one of them: the broker listens
//! on the session view's `/tmp/.X11-unix/X0` itself and hands each accepted
//! connection to the server of the launch the connecting program belongs to,
//! which adopts it (`-handofffd`, SeedDesk's X server patch) and authorizes it
//! exactly as a client it accepted itself. A program belongs to the launch
//! whose control group it is in. One that left that group, as `flatpak run`
//! does, belongs to the launch of its nearest ancestor that is in one. A
//! connection that belongs to no launch with a server is closed: it never
//! reaches another launch's server, nor any other X server.
//!
//! This costs one accept, a few `/proc` reads and one descriptor handoff per
//! connection, and nothing per request: after the handoff the client talks
//! to its server directly.

use super::*;

/// The display every application is shown.
pub(super) const DISPATCHED_SOCKET: &str = "X0";
/// How far up a process's ancestry a program that left its launch's group is
/// followed.
pub(super) const MAX_ANCESTRY: usize = 64;

pub(super) trait ProcessView {
    /// The process's unified control group, as a path below `/sys/fs/cgroup`.
    fn group(&self, pid: u32) -> Option<PathBuf>;
    fn parent(&self, pid: u32) -> Option<u32>;
}

pub(super) struct Procfs;
impl ProcessView for Procfs {
    fn group(&self, pid: u32) -> Option<PathBuf> {
        let document = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        let group = document.lines().find_map(|line| line.strip_prefix("0::"))?;
        Some(Path::new(CONTROL_GROUP_ROOT).join(group.trim_start_matches('/')))
    }
    fn parent(&self, pid: u32) -> Option<u32> {
        process_parent_id(pid).ok()
    }
}

/// Which of `launches` (each a launch's control group directory) the process
/// `pid` belongs to: its own group or one below it, else the nearest
/// ancestor's within [`MAX_ANCESTRY`] steps.
pub(super) fn route(pid: u32, launches: &[&Path], processes: &impl ProcessView) -> Option<usize> {
    let mut current = pid;
    for _ in 0..=MAX_ANCESTRY {
        if let Some(group) = processes.group(current) {
            if let Some(index) = launches.iter().position(|launch| group.starts_with(launch)) {
                return Some(index);
            }
        }
        current = match processes.parent(current) {
            Some(parent) if parent > 1 && parent != current => parent,
            _ => return None,
        };
    }
    None
}

/// The process that connected, as the kernel recorded it at connect.
pub(super) fn peer_pid(stream: &UnixStream) -> io::Result<u32> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    u32::try_from(credentials.pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| io::Error::other("the X client has no process in this namespace"))
}

/// Give one accepted client to a server's `-handofffd` socket: one message,
/// one descriptor. The broker's copy closes when `client` is dropped.
pub(super) fn hand_over(handoff: &OwnedFd, client: &UnixStream) -> io::Result<()> {
    let byte = [0_u8; 1];
    let mut vector = libc::iovec {
        iov_base: byte.as_ptr().cast_mut().cast(),
        iov_len: 1,
    };
    let mut control = [0_u64; 4];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as _;
    let sent = unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), client.as_raw_fd());
        libc::sendmsg(
            handoff.as_raw_fd(),
            &message,
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    if sent == 1 {
        Ok(())
    } else if sent < 0 {
        Err(io::Error::last_os_error())
    } else {
        Err(io::Error::other("the X client handoff was cut short"))
    }
}

/// Bind the session's `:0`. The session view's X11 directory is private to
/// the session, so an entry there can only be one an earlier broker of this
/// session left: a socket is replaced, anything else refuses.
pub(super) fn bind_dispatcher(directory: &Path) -> io::Result<UnixListener> {
    let path = directory.join(DISPATCHED_SOCKET);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&path)?,
        Ok(_) => return Err(io::Error::other("the session's X0 is not a socket")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = seeddesk_core::launches::bind_private(&path)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

impl Runtime {
    /// Accept waiting :0 connections and hand each to its launch's server (or close it), bounded
    /// per turn and under EMFILE like the Wayland listeners; `own` is the dispatcher's event
    /// source.
    pub(super) fn dispatch_x_clients(
        &mut self,
        listener: &UnixListener,
        own: Option<RegistrationToken>,
    ) -> PostAction {
        self.accept_listener_connections(listener, "x11", own, |runtime, stream| {
            runtime.dispatch_x_client(stream, &Procfs);
        })
    }

    pub(super) fn dispatch_x_client(&mut self, stream: UnixStream, processes: &impl ProcessView) {
        let servers: Vec<(&Path, &OwnedFd, u32)> = self
            .wayland
            .xwayland
            .iter()
            .filter_map(|instance| {
                let group = instance.launch.control_group.as_deref()?.parent()?;
                Some((
                    group,
                    instance.launch.handoff.as_ref()?,
                    instance.display_number,
                ))
            })
            .collect();
        let groups: Vec<&Path> = servers.iter().map(|(group, _, _)| *group).collect();
        let routed = peer_pid(&stream)
            .ok()
            .and_then(|pid| route(pid, &groups, processes));
        let Some(index) = routed else {
            info!(
                event = "x_dispatch_client_refused",
                reason = "no_launch_server",
                "a program that belongs to no launch with an X server connected to :0 and was closed"
            );
            return;
        };
        let (_, handoff, display_number) = servers[index];
        match hand_over(handoff, &stream) {
            // One record per X connection, which a program opens a handful of.
            Ok(()) => info!(
                event = "x_dispatch_client_routed",
                display_number, "a program's connection to :0 reached its launch's X server"
            ),
            Err(error) => warn!(event = "x_dispatch_handoff_failed", display_number, %error,
                "a program's connection to :0 could not be given to its launch's X server"),
        }
    }
}

#[cfg(test)]
#[path = "x_dispatch_tests.rs"]
mod tests;

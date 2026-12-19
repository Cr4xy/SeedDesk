//! Which account is on the other end of a connected Unix socket.

use std::{
    io,
    os::fd::{AsFd, AsRawFd},
};

/// Reads SO_PEERCRED directly: across PID namespaces pid is 0, which rustix::net::socket_peercred
/// misreports as an error.
pub fn peer_uid(socket: &impl AsFd) -> io::Result<u32> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the descriptor is borrowed for the whole call, and the kernel
    // writes at most `length` bytes into the complete `ucred`, any bytes of
    // which are valid.
    let result = unsafe {
        libc::getsockopt(
            socket.as_fd().as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    decode_peer_uid(credentials, length)
}

fn decode_peer_uid(credentials: libc::ucred, length: libc::socklen_t) -> io::Result<u32> {
    if length as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::other(
            "The kernel returned incomplete peer credentials.",
        ));
    }
    Ok(credentials.uid)
}

#[cfg(test)]
mod tests {
    use super::{decode_peer_uid, peer_uid};
    use std::{io, os::unix::net::UnixStream};

    #[test]
    fn peer_uid_reads_connected_unix_socket_owner() {
        let (left, right) = UnixStream::pair().expect("unix stream pair");
        // SAFETY: geteuid always succeeds and reads no caller-provided memory.
        let expected = unsafe { libc::geteuid() };
        assert_eq!(peer_uid(&left).expect("left peer uid"), expected);
        assert_eq!(peer_uid(&right).expect("right peer uid"), expected);
    }

    #[test]
    fn decode_peer_uid_rejects_incomplete_or_oversized_ucred_reads() {
        let full = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let credentials = libc::ucred {
            pid: 0,
            uid: 1042,
            gid: 1042,
        };
        assert_eq!(
            decode_peer_uid(credentials, full).expect("complete ucred"),
            1042
        );

        for bad_length in [0, full - 1, full + 1] {
            let error = decode_peer_uid(credentials, bad_length)
                .expect_err("non-exact ucred length must fail");
            assert_eq!(error.kind(), io::ErrorKind::Other);
            assert_eq!(
                error.to_string(),
                "The kernel returned incomplete peer credentials."
            );
        }
    }
}

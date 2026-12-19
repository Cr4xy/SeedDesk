//! Ending a socket for every copy of its descriptor.
//!
//! Every `fork` copies every descriptor the process has open, and the child
//! keeps its copies until its `exec`. A socket another thread merely closes
//! while a spawn is in flight therefore stays open in that child: a peer waiting
//! for the end of a connection sees none, and a listener dropped by its owner
//! still accepts connections, for as long as that child takes to reach its
//! exec. `shutdown` acts on the socket itself rather than on one descriptor,
//! so a connection ended through it reads as ended at once, and a listener
//! refuses every new connection at once, however many copies exist.
//!
//! Wherever the end of a socket tells somebody else something — that a caller
//! left, that a program disconnected, that a server is gone — end it through
//! this module rather than by dropping it.

use std::{
    ops::{Deref, DerefMut},
    os::unix::io::AsRawFd,
};

/// Shut `socket` down in both directions, for every copy of its descriptor.
///
/// A socket that was never connected, or whose peer already left, reports
/// `ENOTCONN`; that is the ended state this asks for, so it is not an error.
pub fn end_socket(socket: &impl AsRawFd) {
    // SAFETY: shutdown only reads the descriptor number; an invalid one fails
    // with EBADF and changes nothing.
    let _ = unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_RDWR) };
}

/// A socket that is shut down, not merely closed, when this value is dropped.
#[derive(Debug)]
pub struct EndOnDrop<T: AsRawFd>(T);

impl<T: AsRawFd> EndOnDrop<T> {
    #[must_use]
    pub fn new(socket: T) -> Self {
        Self(socket)
    }

    /// Transfer ownership without ending the socket. The receiver must retain
    /// the same socket-ending discipline when its use ends.
    #[must_use]
    pub fn into_inner(self) -> T {
        let owned = std::mem::ManuallyDrop::new(self);
        // SAFETY: the sole owned value is moved out once; ManuallyDrop prevents
        // its former guard from ending or dropping the transferred socket.
        unsafe { std::ptr::read(&owned.0) }
    }
}

impl<T: AsRawFd> Deref for EndOnDrop<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: AsRawFd> DerefMut for EndOnDrop<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: AsRawFd> Drop for EndOnDrop<T> {
    fn drop(&mut self) {
        end_socket(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;
    use std::{
        io::{ErrorKind, Read},
        os::unix::net::{UnixListener, UnixStream},
    };

    fn peer_sees_end(peer: &mut UnixStream) -> bool {
        peer.set_nonblocking(true).unwrap();
        let mut byte = [0_u8; 1];
        match peer.read(&mut byte) {
            Ok(0) => true,
            Ok(_) => panic!("the peer read data nobody sent"),
            Err(error) if error.kind() == ErrorKind::WouldBlock => false,
            Err(error) => panic!("read the peer: {error}"),
        }
    }

    #[test]
    fn transferred_connection_stays_live_until_its_new_guard_ends_it() {
        let (ours, mut peer) = UnixStream::pair().unwrap();
        let ours = EndOnDrop::new(ours).into_inner();
        assert!(!peer_sees_end(&mut peer));
        let ours = EndOnDrop::new(ours);
        let _holder = ForkedDescriptorHolder::fork();
        drop(ours);
        assert!(peer_sees_end(&mut peer));
    }

    #[test]
    fn a_closed_connection_stays_open_while_a_fork_holds_it() {
        let (ours, mut peer) = UnixStream::pair().unwrap();
        let _holder = ForkedDescriptorHolder::fork();
        drop(ours);
        assert!(
            !peer_sees_end(&mut peer),
            "this is the window EndOnDrop exists for"
        );
    }

    #[test]
    fn an_ended_connection_reads_as_ended_while_a_fork_holds_it() {
        let (ours, mut peer) = UnixStream::pair().unwrap();
        let ours = EndOnDrop::new(ours);
        let _holder = ForkedDescriptorHolder::fork();
        drop(ours);
        assert!(peer_sees_end(&mut peer));
    }

    #[test]
    fn a_closed_listener_still_accepts_while_a_fork_holds_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("socket");
        let listener = UnixListener::bind(&path).unwrap();
        let _holder = ForkedDescriptorHolder::fork();
        drop(listener);
        assert!(
            UnixStream::connect(&path).is_ok(),
            "this is the window EndOnDrop exists for"
        );
    }

    #[test]
    fn an_ended_listener_refuses_at_once_while_a_fork_holds_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("socket");
        let listener = EndOnDrop::new(UnixListener::bind(&path).unwrap());
        let _holder = ForkedDescriptorHolder::fork();
        drop(listener);
        let refused = UnixStream::connect(&path).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::ConnectionRefused);
    }
}

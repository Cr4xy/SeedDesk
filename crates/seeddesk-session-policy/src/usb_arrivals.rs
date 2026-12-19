//! The kernel's word on USB devices arriving, which is what lets the lock
//! screen refuse a fingerprint reader that was plugged in after it went up.
//!
//! fprintd believes whichever reader answers. A stored print is tied only to
//! the reader's driver and the serial number the device reports about itself,
//! and libfprint has no authenticated channel to a match-on-chip reader: a USB
//! device that copies a genuine reader's identity and says "match" is believed.
//! Nothing here can tell the two apart either. What can be told is when a USB
//! device arrives: the kernel announces every one on a netlink socket any local
//! process may read. A watch opened as the curtain goes up hears about any
//! reader plugged in while the screen is locked, and the lock screen stops
//! believing the fingerprint reader for the rest of that lock. A device
//! plugged in before the lock is not something this can see.
//!
//! A device arriving on a port the firmware calls fixed, one inside the case
//! where a built-in reader sits, is not counted: nobody at the screen can plug
//! anything in there, and a built-in reader can be announced there again when
//! the machine wakes from sleep. Every other arrival is counted, a hub's
//! included. So is anything the watch could not read, including announcements
//! the kernel dropped because nobody read them in time: what cannot be told
//! counts as an arrival.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// Netlink multicast group 1 = kernel uevents (group 2 is udev, later).
const KERNEL_ANNOUNCEMENTS: u32 = 1;
/// Room for one announcement. The kernel never builds one larger than 2048
/// bytes; anything that does not fit is counted rather than read.
const ANNOUNCEMENT_BYTES: usize = 8192;
/// Room asked for announcements waiting between two looks. The kernel caps an
/// unprivileged process at `net.core.rmem_max`, which is fine: an overflow is
/// counted as an arrival, never missed.
const RECEIVE_BUFFER_BYTES: libc::c_int = 1 << 20;
/// Announcements one look reads at most. A machine announcing more than this
/// between two looks is busier than anything a lock screen waits through, and
/// what was left unread cannot be told, so it counts as an arrival.
const MOST_ANNOUNCEMENTS_PER_LOOK: usize = 4096;

#[derive(Debug)]
pub struct ArrivalWatch {
    socket: OwnedFd,
}

impl ArrivalWatch {
    /// Starts listening. Arrivals from this moment on are heard; earlier ones
    /// are not.
    pub fn open() -> io::Result<Self> {
        // SAFETY: socket has no memory preconditions; the result is checked.
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                libc::NETLINK_KOBJECT_UEVENT,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh descriptor this function alone owns.
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };
        let size = RECEIVE_BUFFER_BYTES;
        // Best effort: a smaller buffer only makes an overflow, which counts
        // as an arrival, more likely.
        // SAFETY: the option value points at a live c_int of the given size.
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                std::ptr::from_ref(&size).cast(),
                socklen_of::<libc::c_int>(),
            );
        }
        // SAFETY: an all-zero sockaddr_nl is a valid value of the type.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family =
            libc::sa_family_t::try_from(libc::AF_NETLINK).expect("AF_NETLINK fits sa_family_t");
        address.nl_groups = KERNEL_ANNOUNCEMENTS;
        // SAFETY: the address points at a live sockaddr_nl of the given size.
        let bound = unsafe {
            libc::bind(
                socket.as_raw_fd(),
                std::ptr::from_ref(&address).cast(),
                socklen_of::<libc::sockaddr_nl>(),
            )
        };
        if bound < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { socket })
    }

    /// Reads every announcement waiting and says whether any was a USB device
    /// arriving at a port somebody could reach, or something that could not
    /// be told. Never waits.
    #[must_use]
    pub fn arrived(&self) -> bool {
        arrived_on(&self.socket, &port_is_fixed)
    }
}

fn socklen_of<T>() -> libc::socklen_t {
    libc::socklen_t::try_from(std::mem::size_of::<T>()).expect("socket argument size fits")
}

fn arrived_on(socket: &OwnedFd, fixed: &dyn Fn(&str) -> bool) -> bool {
    let mut buffer = vec![0_u8; ANNOUNCEMENT_BYTES];
    let mut arrived = false;
    for _ in 0..MOST_ANNOUNCEMENTS_PER_LOOK {
        // SAFETY: the buffer is live and writable for its whole length.
        let read = unsafe {
            libc::recv(
                socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT | libc::MSG_TRUNC,
            )
        };
        let Ok(read) = usize::try_from(read) else {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return arrived,
                io::ErrorKind::Interrupted => continue,
                // ENOBUFS above all: the kernel dropped announcements.
                _ => return true,
            }
        };
        // With MSG_TRUNC the length is the announcement's own, so a larger
        // one says it did not fit.
        arrived |= read > buffer.len() || counts_as_arrival(&buffer[..read], fixed);
    }
    true
}

/// Checks whether a NUL-delimited kernel uevent (`KEY=value` fields) is a USB device arriving on a
/// non-fixed `/sys` port.
/// A USB device announces both itself and its interfaces; only the device announcement counts.
fn counts_as_arrival(announcement: &[u8], fixed: &dyn Fn(&str) -> bool) -> bool {
    let (mut action, mut subsystem, mut kind, mut path) = (None, None, None, None);
    for field in announcement.split(|byte| *byte == 0) {
        let Some((key, value)) = std::str::from_utf8(field)
            .ok()
            .and_then(|field| field.split_once('='))
        else {
            continue;
        };
        match key {
            "ACTION" => action = Some(value),
            "SUBSYSTEM" => subsystem = Some(value),
            "DEVTYPE" => kind = Some(value),
            "DEVPATH" => path = Some(value),
            _ => {}
        }
    }
    action == Some("add")
        && subsystem == Some("usb")
        && kind != Some("usb_interface")
        && !path.is_some_and(fixed)
}

/// Whether the firmware says the port a device sits on is inside the case.
/// A device that is already gone, or a path that is not a device's, is not.
fn port_is_fixed(path: &str) -> bool {
    if !path.starts_with("/devices/") || path.split('/').any(|part| part == "..") {
        return false;
    }
    std::fs::read_to_string(format!("/sys{path}/removable"))
        .is_ok_and(|removable| removable.trim() == "fixed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announcement(fields: &[&str]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for field in fields {
            bytes.extend_from_slice(field.as_bytes());
            bytes.push(0);
        }
        bytes
    }

    fn usb_device(action: &str, path: &str) -> Vec<u8> {
        announcement(&[
            &format!("{action}@{path}"),
            &format!("ACTION={action}"),
            &format!("DEVPATH={path}"),
            "SUBSYSTEM=usb",
            "MAJOR=189",
            "MINOR=4",
            "DEVTYPE=usb_device",
            "PRODUCT=6cb/bd/0",
            "TYPE=255/16/255",
            "BUSNUM=003",
            "DEVNUM=005",
            "SEQNUM=4242",
        ])
    }

    const PLUGGED: &str = "/devices/pci0000:00/0000:00:14.0/usb3/3-1";
    const BUILT_IN: &str = "/devices/pci0000:00/0000:00:14.0/usb3/3-9";

    fn only_built_in(path: &str) -> bool {
        path == BUILT_IN
    }

    #[test]
    fn a_usb_device_arriving_at_a_reachable_port_counts() {
        assert!(counts_as_arrival(
            &usb_device("add", PLUGGED),
            &only_built_in
        ));
        // Without a DEVTYPE the device is still a device.
        assert!(counts_as_arrival(
            &announcement(&["ACTION=add", "SUBSYSTEM=usb", &format!("DEVPATH={PLUGGED}")]),
            &only_built_in
        ));
    }

    #[test]
    fn a_built_in_port_interfaces_departures_and_other_subsystems_do_not_count() {
        assert!(!counts_as_arrival(
            &usb_device("add", BUILT_IN),
            &only_built_in
        ));
        assert!(!counts_as_arrival(
            &usb_device("remove", PLUGGED),
            &only_built_in
        ));
        assert!(!counts_as_arrival(
            &usb_device("change", PLUGGED),
            &only_built_in
        ));
        assert!(!counts_as_arrival(
            &announcement(&[
                "ACTION=add",
                &format!("DEVPATH={PLUGGED}/3-1:1.0"),
                "SUBSYSTEM=usb",
                "DEVTYPE=usb_interface",
            ]),
            &only_built_in
        ));
        assert!(!counts_as_arrival(
            &announcement(&[
                "ACTION=add",
                "DEVPATH=/devices/virtual/net/tap0",
                "SUBSYSTEM=net",
            ]),
            &only_built_in
        ));
        assert!(!counts_as_arrival(b"", &only_built_in));
    }

    #[test]
    fn only_a_device_path_is_ever_read_for_its_port() {
        assert!(!port_is_fixed("/etc/passwd"));
        assert!(!port_is_fixed("/devices/../../etc"));
        assert!(!port_is_fixed("/devices/no-such-device-anywhere"));
    }

    /// A datagram pair stands in for the kernel's socket: the reading loop is
    /// the same, and what it is handed is exact.
    fn datagrams() -> (OwnedFd, OwnedFd) {
        let mut pair = [0; 2];
        // SAFETY: `pair` is live and holds the two descriptors written.
        let made = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
                0,
                pair.as_mut_ptr(),
            )
        };
        assert_eq!(made, 0, "{}", io::Error::last_os_error());
        // SAFETY: both descriptors are fresh and owned here alone.
        unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) }
    }

    fn send(socket: &OwnedFd, bytes: &[u8]) {
        // SAFETY: the bytes are live for their whole length.
        let sent = unsafe { libc::send(socket.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), 0) };
        assert_eq!(usize::try_from(sent).ok(), Some(bytes.len()));
    }

    #[test]
    fn a_look_reads_everything_waiting_and_reports_an_arrival_among_it_once() {
        let (watch, kernel) = datagrams();
        assert!(!arrived_on(&watch, &only_built_in), "nothing waiting");
        send(&kernel, &usb_device("remove", PLUGGED));
        send(&kernel, &usb_device("add", BUILT_IN));
        assert!(!arrived_on(&watch, &only_built_in));
        send(&kernel, &usb_device("add", BUILT_IN));
        send(&kernel, &usb_device("add", PLUGGED));
        send(&kernel, &usb_device("change", PLUGGED));
        assert!(arrived_on(&watch, &only_built_in));
        assert!(
            !arrived_on(&watch, &only_built_in),
            "what was read is not reported again"
        );
    }

    #[test]
    fn an_announcement_too_large_to_read_counts_as_an_arrival() {
        let (watch, kernel) = datagrams();
        send(&kernel, &vec![b'x'; ANNOUNCEMENT_BYTES + 1]);
        assert!(arrived_on(&watch, &only_built_in));
    }

    #[test]
    fn a_socket_that_cannot_be_read_counts_as_an_arrival() {
        // A stream socket that was never connected refuses every read, as a
        // watch the kernel had to drop announcements for refuses its next one.
        // SAFETY: socket has no memory preconditions; the result is checked.
        let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        assert!(raw >= 0, "{}", io::Error::last_os_error());
        // SAFETY: `raw` is fresh and owned here alone.
        let unconnected = unsafe { OwnedFd::from_raw_fd(raw) };
        assert!(arrived_on(&unconnected, &only_built_in));
    }
}

use super::*;
use std::collections::HashMap;

struct Processes {
    groups: HashMap<u32, PathBuf>,
    parents: HashMap<u32, u32>,
}
impl ProcessView for Processes {
    fn group(&self, pid: u32) -> Option<PathBuf> {
        self.groups.get(&pid).cloned()
    }
    fn parent(&self, pid: u32) -> Option<u32> {
        self.parents.get(&pid).copied()
    }
}

const APPS: &str =
    "/sys/fs/cgroup/user.slice/user-1000.slice/session-3.scope/seeddesk/seeddesk-applications";

fn launch(serial: u32) -> PathBuf {
    Path::new(APPS).join(format!("launch-{serial}"))
}

#[test]
fn a_client_reaches_the_server_of_the_launch_whose_group_it_is_in() {
    let (one, two, ten) = (launch(1), launch(2), launch(10));
    let launches = [one.as_path(), two.as_path(), ten.as_path()];
    let processes = Processes {
        groups: HashMap::from([
            (100, launch(2)),
            // A program that made a group of its own below its launch's.
            (101, launch(10).join("inner")),
            // Not launch-1: groups compare by whole components.
            (102, Path::new(APPS).join("launch-10")),
        ]),
        parents: HashMap::new(),
    };
    assert_eq!(route(100, &launches, &processes), Some(1));
    assert_eq!(route(101, &launches, &processes), Some(2));
    assert_eq!(route(102, &launches, &processes), Some(2));
}

#[test]
fn a_program_that_left_its_launch_group_belongs_to_its_nearest_launched_ancestor() {
    let one = launch(1);
    let launches = [one.as_path()];
    let elsewhere = PathBuf::from(
        "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-x.scope",
    );
    let processes = Processes {
        groups: HashMap::from([(300, elsewhere.clone()), (200, elsewhere), (100, launch(1))]),
        parents: HashMap::from([(300, 200), (200, 100), (100, 1)]),
    };
    assert_eq!(route(300, &launches, &processes), Some(0));
}

#[test]
fn a_client_of_no_launch_is_closed_rather_than_guessed() {
    let one = launch(1);
    let launches = [one.as_path()];
    let broker = PathBuf::from(
        "/sys/fs/cgroup/user.slice/user-1000.slice/session-3.scope/seeddesk/seeddesk-generation",
    );
    // The broker's own processes, an orphan reparented to init, a cycle and
    // an ancestry longer than the bound all belong to no launch.
    let mut parents = HashMap::from([(400, 1), (500, 501), (501, 500)]);
    let mut groups = HashMap::from([(10, broker), (400, PathBuf::from("/sys/fs/cgroup/other"))]);
    for pid in 1000..1000 + MAX_ANCESTRY as u32 + 1 {
        parents.insert(pid, pid + 1);
        groups.insert(pid, PathBuf::from("/sys/fs/cgroup/other"));
    }
    groups.insert(1000 + MAX_ANCESTRY as u32 + 1, launch(1));
    let processes = Processes { groups, parents };
    for pid in [10, 400, 500, 1000] {
        assert_eq!(route(pid, &launches, &processes), None, "{pid}");
    }
    // One step shorter is within the bound.
    assert_eq!(route(1001, &launches, &processes), Some(0));
    assert_eq!(route(10, &[], &processes), None);
}

#[test]
fn a_handed_over_client_arrives_as_one_message_with_one_descriptor() {
    let (broker, server) = seeddesk_core::launches::seqpacket_pair().unwrap();
    let (client, accepted) = UnixStream::pair().unwrap();
    hand_over(&broker, &accepted).unwrap();
    let expected = File::from(OwnedFd::from(accepted.try_clone().unwrap()))
        .metadata()
        .unwrap()
        .ino();
    drop(accepted);
    let mut byte = [0_u8; 4];
    let mut vector = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: byte.len(),
    };
    let mut control = [0_u64; 8];
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control) as _;
    let received =
        unsafe { libc::recvmsg(server.as_raw_fd(), &raw mut message, libc::MSG_CMSG_CLOEXEC) };
    assert_eq!(received, 1);
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    assert!(!header.is_null());
    let header_ref = unsafe { &*header };
    assert_eq!(
        (header_ref.cmsg_level, header_ref.cmsg_type),
        (libc::SOL_SOCKET, libc::SCM_RIGHTS)
    );
    assert_eq!(header_ref.cmsg_len as usize, unsafe {
        libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32)
    } as usize);
    let fd = unsafe { std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<RawFd>()) };
    let adopted = unsafe { OwnedFd::from_raw_fd(fd) };
    assert_eq!(File::from(adopted).metadata().unwrap().ino(), expected);
    // The connection's peer is still the original client.
    assert_eq!(peer_pid(&client).unwrap(), std::process::id());
}

#[test]
fn the_dispatcher_replaces_only_an_earlier_socket() {
    let directory = tempfile::tempdir().unwrap();
    let first = bind_dispatcher(directory.path()).unwrap();
    drop(first);
    // The socket an earlier broker of the session left is replaced.
    let listener = bind_dispatcher(directory.path()).unwrap();
    let connected = UnixStream::connect(directory.path().join(DISPATCHED_SOCKET)).unwrap();
    assert!(listener.accept().is_ok());
    drop(connected);
    drop(listener);
    fs::remove_file(directory.path().join(DISPATCHED_SOCKET)).unwrap();
    seeddesk_atomic_file::write(directory.path().join(DISPATCHED_SOCKET), b"not a socket").unwrap();
    assert!(bind_dispatcher(directory.path()).is_err());
}

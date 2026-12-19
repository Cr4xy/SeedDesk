use super::*;
use crate::evaluate_bpf as evaluate;
use std::collections::BTreeSet;

fn decision(filter: &Filter, abi: Abi, nr: u32, args: [u64; 6]) -> u32 {
    evaluate(
        &filter.code[..filter.len],
        &sys::SeccompData {
            nr: nr as i32,
            arch: abi.arch,
            args,
            ..Default::default()
        },
    )
}

#[test]
fn the_actual_filter_allows_only_native_wait_exit_and_the_exact_connected_ready_fd() {
    let fd = 7;
    let message = 0x1234567887654321;
    for abi in [X86_64, AARCH64] {
        let filter = Filter::new(abi, fd, message);
        let send = [fd as u64, message, 7, 0x4000, 0, 0];
        let wait = [0, 0, 0, 0, 8, 0];
        for nr in 0..1024 {
            for args in [send, wait, [fd as u64, 0, 0, 0, 0, 0]] {
                let expected = nr == abi.exit
                    || nr == abi.exit_group
                    || nr == abi.sendto && args == send
                    || nr == abi.close && args[0] == fd as u64
                    || nr == abi.ppoll && args[..5] == wait[..5];
                assert_eq!(
                    decision(&filter, abi, nr, args),
                    if expected { ALLOW } else { KILL },
                    "arch={:x} nr={nr} args={args:?}",
                    abi.arch
                );
                // x32 uses the x86_64 audit tag but distinct syscall numbers.
                assert_eq!(decision(&filter, abi, nr | 0x40000000, args), KILL);
            }
        }
        for arch in [0, 0x40000003, 0x40000028, 0x800000b7, abi.arch ^ 1] {
            let data = sys::SeccompData {
                nr: abi.exit as i32,
                arch,
                ..Default::default()
            };
            assert_eq!(evaluate(&filter.code[..filter.len], &data), KILL);
        }
        assert_eq!(decision(&filter, abi, u32::MAX, send), KILL);
        for (nr, original, checked_arguments) in [(abi.sendto, send, 6), (abi.ppoll, wait, 5)] {
            for index in 0..checked_arguments {
                for changed_bit in [1, 1_u64 << 32, 1_u64 << 63] {
                    let mut args = original;
                    args[index] ^= changed_bit;
                    assert_eq!(
                        decision(&filter, abi, nr, args),
                        KILL,
                        "arch={:x} nr={nr} changed argument {index}: {args:?}",
                        abi.arch
                    );
                }
            }
        }
        for wrong_fd in [0, 1, 2, 8, u32::MAX as u64, (1_u64 << 32) | fd as u64] {
            assert_eq!(
                decision(&filter, abi, abi.close, [wrong_fd, 0, 0, 0, 0, 0]),
                KILL
            );
        }
    }
}

struct Setup {
    fd: i32,
    ambient: u64,
    bounding: u64,
    epi: [u64; 3],
    securebits: u32,
    nnp: bool,
    dumpable: bool,
    single: bool,
    installed: bool,
    fds: BTreeSet<u32>,
    calls: usize,
    fail: Option<usize>,
    ready: usize,
}
impl Setup {
    fn new(fd: i32) -> Self {
        Self {
            fd,
            ambient: u64::MAX,
            bounding: (1_u64 << 41) - 1,
            epi: [u64::MAX; 3],
            securebits: 0,
            nnp: false,
            dumpable: true,
            single: false,
            installed: false,
            fds: [0, 1, 2, 3, fd as u32, 1023, 1_000_001]
                .into_iter()
                .collect(),
            calls: 0,
            fail: None,
            ready: 0,
        }
    }
    fn call(&mut self, op: Operation<'_>) -> io::Result<i32> {
        let index = self.calls;
        self.calls += 1;
        if self.fail == Some(index) {
            return Err(io::Error::from_raw_os_error(1));
        }
        match op {
            Operation::SingleTask => {
                assert_eq!(index, 0);
                self.single = true;
            }
            Operation::Prctl(option, argument) => {
                assert!(self.single);
                match (option, argument) {
                    (47, 4) => self.ambient = 0,
                    (28, bits) => {
                        assert_eq!(self.ambient, 0);
                        // All four lock bits, KEEP_CAPS disabled, root fixup and
                        // ambient regain disabled, before dropping SETPCAP.
                        assert_eq!(bits & 0xaa, 0xaa);
                        assert_eq!(bits & 0x10, 0);
                        assert_eq!(bits & 0x45, 0x45);
                        self.securebits = bits;
                    }
                    (23, 41) => return Err(io::Error::from_raw_os_error(22)),
                    (23, cap @ 0..=40) => return Ok(((self.bounding >> cap) & 1) as i32),
                    (24, cap @ 0..=40) => {
                        assert_ne!(self.securebits, 0);
                        assert_ne!(self.epi[0], 0, "SETPCAP must still be effective");
                        self.bounding &= !(1_u64 << cap);
                    }
                    (4, 0) => {
                        assert_eq!(self.epi, [0; 3]);
                        self.dumpable = false;
                    }
                    (38, 1) => {
                        assert_eq!(self.epi, [0; 3]);
                        assert!(!self.dumpable, "the holder must not be dumpable");
                        self.nnp = true;
                    }
                    _ => panic!("unexpected prctl {option}/{argument}"),
                }
            }
            Operation::ClearCapabilities => {
                assert_eq!(self.bounding, 0);
                self.epi = [0; 3];
            }
            Operation::CloseRange(first, last) => {
                assert!(self.nnp);
                assert!(!(first..=last).contains(&(self.fd as u32)));
                self.fds.retain(|fd| !(first..=last).contains(fd));
            }
            Operation::Install(program) => {
                assert!(!self.dumpable);
                assert_eq!(self.ambient, 0);
                assert_eq!(self.bounding, 0);
                assert_eq!(self.epi, [0; 3]);
                assert!(self.nnp);
                assert_eq!(self.fds, [self.fd as u32].into_iter().collect());
                let code =
                    unsafe { std::slice::from_raw_parts(program.filter, program.len as usize) };
                let data = sys::SeccompData {
                    nr: NATIVE.sendto as i32,
                    arch: NATIVE.arch,
                    args: [self.fd as u64, READY.as_ptr() as u64, 7, 0x4000, 0, 0],
                    ..Default::default()
                };
                assert_eq!(evaluate(code, &data), ALLOW);
                self.installed = true;
            }
            Operation::Ready(fd) => {
                assert!(
                    self.installed,
                    "readiness preceded irreversible restrictions"
                );
                assert_eq!(fd, self.fd);
                self.ready += 1;
                return Ok(7);
            }
            Operation::Close(fd) => {
                assert!(self.installed);
                assert!(self.fds.remove(&(fd as u32)));
            }
        }
        Ok(0)
    }
}
fn activate(setup: &mut Setup) -> io::Result<()> {
    let filter = Filter::new(NATIVE, setup.fd, READY.as_ptr() as u64);
    let program = sys::FilterProgram {
        len: filter.len as u16,
        filter: filter.code.as_ptr(),
    };
    activate_with(setup.fd, &program, |operation| setup.call(operation))
}

#[test]
fn setup_closes_all_inherited_authority_and_every_failed_restriction_prevents_ready() {
    for fd in [0, 7, 1024] {
        let mut success = Setup::new(fd);
        activate(&mut success).unwrap();
        assert_eq!(success.ready, 1);
        assert!(success.fds.is_empty());
        let count = success.calls;
        // Include every read/drop operation, both FD ranges and installation.
        for failure in 0..count {
            let mut setup = Setup::new(fd);
            setup.fail = Some(failure);
            assert!(
                activate(&mut setup).is_err(),
                "failure {failure} was ignored"
            );
            assert_eq!(
                setup.ready,
                usize::from(failure == count - 1),
                "failure {failure} announced premature readiness"
            );
        }
    }
}

#[test]
fn nonzero_tsync_short_send_and_unexpected_capability_answers_fail_closed() {
    let filter = Filter::new(NATIVE, 7, READY.as_ptr() as u64);
    let program = sys::FilterProgram {
        len: filter.len as u16,
        filter: filter.code.as_ptr(),
    };
    for refusal in [0, 1, 2, 3] {
        let mut setup = Setup::new(7);
        assert!(activate_with(7, &program, |op| {
            match (&op, refusal) {
                (Operation::Install(_), 0) => Ok(12345), // positive TID: TSYNC failed
                (Operation::Prctl(23, 0), 1) => Ok(2),
                (Operation::Prctl(23, 0), 2) => Err(io::Error::from_raw_os_error(22)),
                (Operation::Ready(_), 3) => {
                    assert!(setup.installed);
                    Ok(6)
                }
                _ => setup.call(op),
            }
        })
        .is_err());
        assert_eq!(setup.ready, 0);
    }
}

#[test]
fn single_task_proof_refuses_empty_multiple_or_unreadable_task_directories() {
    let tasks = tempfile::tempdir().unwrap();
    assert!(require_single_task(tasks.path()).is_err());
    fs::create_dir(tasks.path().join("123")).unwrap();
    require_single_task(tasks.path()).unwrap();
    fs::create_dir(tasks.path().join("456")).unwrap();
    assert!(require_single_task(tasks.path()).is_err());
    assert!(require_single_task(&tasks.path().join("missing")).is_err());
}

#[test]
fn the_post_filter_syscall_sends_the_fixed_rodata_to_the_preconnected_socket() {
    let (socket, receiver) = UnixDatagram::pair().unwrap();
    let mut setup = Setup::new(socket.as_raw_fd());
    let filter = Filter::new(NATIVE, setup.fd, READY.as_ptr() as u64);
    let program = sys::FilterProgram {
        len: filter.len as u16,
        filter: filter.code.as_ptr(),
    };
    activate_with(setup.fd, &program, |op| match op {
        Operation::Ready(fd) => {
            assert!(setup.installed);
            perform(Operation::Ready(fd))
        }
        _ => setup.call(op),
    })
    .unwrap();
    let mut body = [0; 32];
    receiver.set_nonblocking(true).unwrap();
    let n = receiver.recv(&mut body).unwrap();
    assert_eq!(&body[..n], b"READY=1");
    assert_eq!(
        receiver.recv(&mut body).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[inline(never)]
fn dirty_stack() {
    let junk = [0xa5_u8; 16384];
    std::hint::black_box(&junk);
}

#[test]
fn the_installed_filter_admits_the_holders_own_ready_and_close_calls() {
    // The real kernel filter, over a stack whose old contents are nonzero:
    // an argument passed narrower than the word the filter compares would
    // carry them and be killed.
    let (socket, receiver) = UnixDatagram::pair().unwrap();
    let fd = socket.as_raw_fd();
    let filter = Filter::new(NATIVE, fd, READY.as_ptr() as u64);
    let program = sys::FilterProgram {
        len: filter.len as u16,
        filter: filter.code.as_ptr(),
    };
    let pid = unsafe { sys::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        // Only async-signal-safe direct calls in the forked child.
        unsafe {
            if sys::prctl(38, 1_u64, 0_u64, 0_u64, 0_u64) != 0
                || sys::syscall(sys::SYS_SECCOMP, 1_u32, 1_u32, &raw const program) != 0
            {
                sys::_exit(2);
            }
        }
        dirty_stack();
        let sent = perform(Operation::Ready(fd));
        dirty_stack();
        let closed = perform(Operation::Close(fd));
        unsafe { sys::_exit(i32::from(sent.ok() != Some(7) || closed.ok() != Some(0))) }
    }
    let mut status = 0;
    assert_eq!(unsafe { sys::waitpid(pid, &raw mut status, 0) }, pid);
    assert_eq!(
        status, 0,
        "the holder's own calls broke its filter: {status:#x}"
    );
    let mut body = [0; 32];
    let n = receiver.recv(&mut body).unwrap();
    assert_eq!(&body[..n], b"READY=1");
}

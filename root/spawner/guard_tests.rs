use super::*;
use crate::evaluate_bpf as evaluate;

fn decision(filter: &GuardFilter, nr: u32, args: [u64; 6]) -> u32 {
    evaluate(
        &filter.code[..filter.len],
        &sys::SeccompData {
            nr: nr as i32,
            arch: NATIVE,
            args,
            ..Default::default()
        },
    )
}

#[test]
fn the_guard_may_only_wait_read_addresses_and_answer_its_own_listener() {
    let listener = 5;
    let filter = GuardFilter::new(listener);
    let abi = GUARD_NATIVE;
    for request in [receive_request(), send_request(), valid_request()] {
        assert_eq!(
            decision(&filter, abi.ioctl, [5, request, 0, 0, 0, 0]),
            ALLOW
        );
        // Another descriptor, or the request with a high word set, is killed.
        assert_eq!(decision(&filter, abi.ioctl, [6, request, 0, 0, 0, 0]), KILL);
        assert_eq!(
            decision(&filter, abi.ioctl, [5 | 1 << 32, request, 0, 0, 0, 0]),
            KILL
        );
        assert_eq!(
            decision(&filter, abi.ioctl, [5, request | 1 << 40, 0, 0, 0, 0]),
            KILL
        );
    }
    // ADDFD, the request that injects a descriptor into a trapped task.
    let add_descriptor = ioctl(1, 3, 24);
    assert_eq!(
        decision(&filter, abi.ioctl, [5, add_descriptor, 0, 0, 0, 0]),
        KILL
    );
    assert_eq!(
        decision(&filter, abi.process_vm_readv, [7, 1, 1, 2, 1, 0]),
        ALLOW
    );
    for args in [[7, 1, 2, 2, 1, 0], [7, 1, 1, 2, 2, 0], [7, 1, 1, 2, 1, 1]] {
        assert_eq!(decision(&filter, abi.process_vm_readv, args), KILL);
    }
    assert_eq!(decision(&filter, abi.ppoll, [1, 1, 0, 0, 8, 0]), ALLOW);
    assert_eq!(decision(&filter, abi.ppoll, [1, 1, 1, 0, 8, 0]), KILL);
    assert_eq!(decision(&filter, abi.ppoll, [1, 2, 0, 0, 8, 0]), KILL);
    // Writes reach the journal stream alone.
    assert_eq!(
        decision(&filter, abi.write, [2, 0x1000, 64, 0, 0, 0]),
        ALLOW
    );
    assert_eq!(decision(&filter, abi.write, [5, 0x1000, 64, 0, 0, 0]), KILL);
    for nr in [
        abi.exit,
        abi.exit_group,
        abi.rt_sigreturn,
        abi.restart_syscall,
    ] {
        assert_eq!(decision(&filter, nr, [0; 6]), ALLOW);
    }
    // Writing memory, tracing, opening, executing, writing and signalling.
    let forbidden: &[u32] = if cfg!(target_arch = "x86_64") {
        &[311, 101, 257, 59, 322, 62, 56, 435, 317]
    } else {
        &[271, 117, 56, 221, 281, 129, 220, 435, 277]
    };
    for &nr in forbidden {
        assert_eq!(decision(&filter, nr, [5, 0, 0, 0, 0, 0]), KILL, "{nr}");
    }
    let foreign = sys::SeccompData {
        nr: abi.exit as i32,
        arch: COMPAT,
        ..Default::default()
    };
    assert_eq!(evaluate(&filter.code[..filter.len], &foreign), KILL);
}

#[test]
fn the_guard_drops_root_before_it_keeps_only_the_right_to_read_memory() {
    let mut steps = Vec::new();
    confine_guard(5, (987, 986), 40, |step| {
        steps.push(step);
        Ok(())
    })
    .unwrap();
    let bounding: Vec<_> = steps
        .iter()
        .take_while(|step| matches!(step, GuardStep::DropBounding(_)))
        .collect();
    assert_eq!(bounding.len(), 40);
    assert!(!bounding.contains(&&GuardStep::DropBounding(CAP_SYS_PTRACE)));
    assert_eq!(
        &steps[40..],
        [
            GuardStep::Securebits,
            GuardStep::ClearGroups,
            GuardStep::Group(986),
            GuardStep::User(987),
            GuardStep::Capabilities,
            GuardStep::ClearAmbient,
            GuardStep::NoNewPrivileges,
            GuardStep::NotDumpable,
            GuardStep::CloseAllBut(5),
            GuardStep::Install,
        ]
    );
    // Every failure stops before the guard serves anything.
    for failing in 0..steps.len() {
        let mut taken = 0;
        let result = confine_guard(5, (987, 986), 40, |_| {
            taken += 1;
            if taken == failing + 1 {
                Err(io::Error::from_raw_os_error(1))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(taken, failing + 1);
    }
    assert!(confine_guard(5, (0, 986), 40, |_| Ok(())).is_err());
    assert!(confine_guard(5, (987, 0), 40, |_| Ok(())).is_err());
}

fn connect(address: Vec<u8>) -> (sys::Notification, Vec<u8>) {
    let notification = sys::Notification {
        pid: 42,
        data: sys::SeccompData {
            arch: NATIVE,
            nr: CONNECT as i32,
            args: [3, 0x1000, address.len() as u64, 0, 0, 0],
            ..Default::default()
        },
        ..Default::default()
    };
    (notification, address)
}

fn abstract_address(display: &str) -> Vec<u8> {
    let mut address = vec![1, 0, 0];
    address.extend(format!("/tmp/.X11-unix/X{display}").bytes());
    address
}

#[test]
fn only_abstract_numeric_x11_is_refused_and_unreadable_input_continues() {
    let (refused, memory) = connect(abstract_address("0"));
    let mut read = |pid: u32, address: u64, buffer: &mut [u8]| -> io::Result<()> {
        assert_eq!((pid, address), (42, 0x1000));
        buffer.copy_from_slice(&memory[..buffer.len()]);
        Ok(())
    };
    assert!(session_refuses(&refused, &mut read));
    let mut path = abstract_address("0");
    path[2] = b'/';
    for address in [path, abstract_address("socket"), vec![1, 0, 0, b'@']] {
        let (notification, memory) = connect(address);
        let mut read = |_: u32, _: u64, buffer: &mut [u8]| -> io::Result<()> {
            buffer.copy_from_slice(&memory[..buffer.len()]);
            Ok(())
        };
        assert!(!session_refuses(&notification, &mut read));
    }
    // Unreadable memory, as for a task an LSM keeps the guard from, and
    // lengths no address has continue unread.
    let (notification, _) = connect(abstract_address("0"));
    assert!(!session_refuses(
        &notification,
        &mut |_: u32, _: u64, _: &mut [u8]| { Err(io::Error::from_raw_os_error(1)) }
    ));
    for length in [0, 1, 111, u64::MAX] {
        let (mut notification, _) = connect(abstract_address("0"));
        notification.data.args[2] = length;
        assert!(!session_refuses(
            &notification,
            &mut |_: u32, _: u64, _: &mut [u8]| { panic!("an out-of-range length was read") }
        ));
    }
}

// Only x86_64 has a compatibility ABI with socketcall.
#[cfg(target_arch = "x86_64")]
#[test]
fn compatibility_socketcall_reads_its_argument_block_first() {
    let address = abstract_address("7");
    let mut block = [0_u8; 12];
    block[4..8].copy_from_slice(&0x2000_u32.to_ne_bytes());
    block[8..12].copy_from_slice(&(address.len() as u32).to_ne_bytes());
    let notification = sys::Notification {
        pid: 9,
        data: sys::SeccompData {
            arch: COMPAT,
            nr: SOCKETCALL as i32,
            args: [3, 0x3000, 0, 0, 0, 0],
            ..Default::default()
        },
        ..Default::default()
    };
    let mut read = |_: u32, at: u64, buffer: &mut [u8]| -> io::Result<()> {
        match at {
            0x3000 => buffer.copy_from_slice(&block),
            0x2000 => buffer.copy_from_slice(&address),
            _ => panic!("unexpected address {at:#x}"),
        }
        Ok(())
    };
    assert!(session_refuses(&notification, &mut read));
}

#[test]
fn a_refusal_record_names_only_the_requested_display() {
    let mut buffer = [0_u8; 192];
    for (requested, expected) in [(0, "0"), (42, "42"), (u32::MAX, "4294967295")] {
        let length = refusal_record(requested, &mut buffer);
        let record = std::str::from_utf8(&buffer[..length]).unwrap();
        assert_eq!(
            record,
            format!("{{\"fields\":{{\"event\":\"application_x11_abstract_fallback\",\"component\":\"seeddesk-x11-guard\",\"reason\":\"session_filesystem_socket\",\"requested_display\":{expected},\"presented_display\":0}}}}\n")
        );
    }
}

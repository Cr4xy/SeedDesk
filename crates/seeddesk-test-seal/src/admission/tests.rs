//! The lease check and the memory admission, on injected readings and a
//! lease file of the test's own.

use super::*;
use std::os::fd::AsRawFd;

fn room(available: u64) -> Room {
    Room {
        available,
        cgroup: None,
    }
}

#[test]
fn the_first_copy_always_starts_whatever_memory_says() {
    assert_eq!(decide(COPY_ESTIMATE_BYTES, &[], room(0)), Ok(()));
}

#[test]
fn a_copy_waits_while_the_running_copies_may_still_grow_into_the_room() {
    let estimate = 500 * MIB;
    let free = HEADROOM_BYTES + 3 * estimate;
    assert_eq!(decide(estimate, &[0, 0], room(free)), Ok(()));
    assert_eq!(
        decide(estimate, &[0, 0], room(free - 1)),
        Err(MemoryWait {
            needed: 3 * estimate,
            room: free - 1,
            running: 2
        })
    );
    // Grown copies already show in what is available: only the rest counts.
    assert_eq!(
        decide(
            estimate,
            &[estimate, estimate],
            room(HEADROOM_BYTES + estimate)
        ),
        Ok(())
    );
    // A copy larger than the estimate reserves nothing more.
    assert_eq!(
        decide(estimate, &[4 * estimate], room(HEADROOM_BYTES + estimate)),
        Ok(())
    );
}

#[test]
fn the_cgroup_ceiling_bounds_what_the_host_would_give() {
    let estimate = 500 * MIB;
    let generous = 64 * GIB;
    let tight = Room {
        available: generous,
        cgroup: Some(HEADROOM_BYTES + estimate),
    };
    assert!(decide(estimate, &[0], tight).is_err());
    let wide = Room {
        available: generous,
        cgroup: Some(HEADROOM_BYTES + 2 * estimate),
    };
    assert_eq!(decide(estimate, &[0], wide), Ok(()));
    let host_tighter = Room {
        available: HEADROOM_BYTES,
        cgroup: Some(generous),
    };
    assert!(decide(estimate, &[0], host_tighter).is_err());
}

#[test]
fn a_wait_says_what_it_waits_for() {
    let text = MemoryWait {
        needed: 1024 * MIB,
        room: 700 * MIB,
        running: 3,
    }
    .describe();
    assert!(text.contains("1024 MiB"), "{text}");
    assert!(text.contains("3 copies this test process runs"), "{text}");
    assert!(text.contains("700 MiB are free"), "{text}");
}

#[test]
fn available_memory_and_cgroup_room_are_read_as_the_kernel_writes_them() {
    assert_eq!(
        mem_available("MemTotal:       65843212 kB\nMemFree:  1 kB\nMemAvailable:   52310244 kB\n"),
        Some(52_310_244 * 1024)
    );
    assert_eq!(mem_available("MemTotal: 1 kB\n"), None);

    let tree = tempfile_directory();
    let group = tree.join("seeddesk-background-work.service");
    let job = group.join("job-3");
    std::fs::create_dir_all(&job).unwrap();
    seeddesk_atomic_file::write(tree.join("memory.stat"), "anon 1\n").unwrap();
    seeddesk_atomic_file::write(job.join("memory.high"), "max\n").unwrap();
    seeddesk_atomic_file::write(job.join("memory.max"), "max\n").unwrap();
    seeddesk_atomic_file::write(job.join("memory.stat"), format!("anon {}\n", GIB)).unwrap();
    assert_eq!(
        cgroup_room(&tree, "/seeddesk-background-work.service/job-3", None),
        None,
        "no ceiling anywhere"
    );
    seeddesk_atomic_file::write(group.join("memory.high"), format!("{}\n", 20 * GIB)).unwrap();
    seeddesk_atomic_file::write(group.join("memory.max"), "max\n").unwrap();
    seeddesk_atomic_file::write(
        group.join("memory.stat"),
        format!("anon {}\nfile {}\nshmem {}\n", 12 * GIB, 30 * GIB, GIB),
    )
    .unwrap();
    assert_eq!(
        cgroup_room(&tree, "/seeddesk-background-work.service/job-3", None),
        Some(7 * GIB),
        "the group's ceiling less its anonymous and shared memory; file cache is reclaimable"
    );
    seeddesk_atomic_file::write(job.join("memory.max"), format!("{}\n", 2 * GIB)).unwrap();
    assert_eq!(
        cgroup_room(&tree, "/seeddesk-background-work.service/job-3", None),
        Some(GIB),
        "the tightest ceiling on the way up"
    );
    assert_eq!(cgroup_room(&tree, "/elsewhere/hidden", None), None);

    // A test's own cgroup holds it to two gigabytes, which the kernel
    // enforces by ending the test: only the ceilings it shares count.
    let test = job.join("test-7");
    std::fs::create_dir_all(&test).unwrap();
    seeddesk_atomic_file::write(test.join("memory.max"), format!("{}\n", 2 * GIB)).unwrap();
    seeddesk_atomic_file::write(test.join("memory.stat"), format!("anon {}\n", GIB)).unwrap();
    seeddesk_atomic_file::write(job.join("memory.max"), format!("{}\n", 16 * GIB)).unwrap();
    let own = "/seeddesk-background-work.service/job-3/test-7";
    assert_eq!(
        cgroup_room(&tree, own, None),
        Some(GIB),
        "the test's own ceiling, unexempted"
    );
    assert_eq!(
        cgroup_room(&tree, own, Some(test.as_path())),
        Some(7 * GIB),
        "only the ceilings the test shares with other work"
    );
    std::fs::remove_dir_all(&tree).unwrap();
}

fn tempfile_directory() -> PathBuf {
    // A name of this directory's own: the process and a count of the
    // directories it made, skipping one an earlier process of the same
    // number left behind.
    static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    loop {
        let unique = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "seeddesk-seal-admission-{}-{unique}",
            std::process::id()
        ));
        match std::fs::create_dir(&directory) {
            Ok(()) => return directory,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("create {}: {error}", directory.display()),
        }
    }
}

/// A lease file as the scheduler's supervisor writes one: `token`'s record
/// at `record`, and its byte held by a descriptor of its own, as the
/// supervisor holds it for as long as the run lasts.
fn lease_file(directory: &Path, record: u64, token: &str) -> (PathBuf, std::fs::File) {
    let path = directory.join("lease");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .unwrap();
    let payload = format!("{{\"job\":\"tests-x\",\"lease\":\"{token}\"}}");
    file.write_all_at(&(payload.len() as u32).to_be_bytes(), record)
        .unwrap();
    file.write_all_at(payload.as_bytes(), record + 4).unwrap();
    (path, file)
}

fn hold(file: &std::fs::File, byte: u64) {
    // SAFETY: as in `byte_held`; F_OFD_SETLK only reads the struct.
    unsafe {
        let mut request: libc::flock = std::mem::zeroed();
        request.l_type = libc::F_WRLCK as libc::c_short;
        request.l_whence = libc::SEEK_SET as libc::c_short;
        request.l_start = byte as libc::off_t;
        request.l_len = 1;
        assert_eq!(
            libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &request),
            0
        );
    }
}

#[test]
fn a_live_lease_admits_and_every_other_one_refuses() {
    let directory = tempfile_directory();
    let (path, requester) = lease_file(&directory, 4096, "c0ffee");
    let value =
        |token: &str| OsString::from(format!("1:3760:4096:1024:{token}:{}", path.display()));

    let unheld = check_admitted(Some(&value("c0ffee"))).unwrap_err();
    assert!(unheld.contains("nothing holds the lease"), "{unheld}");

    hold(&requester, 3760);
    assert_eq!(check_admitted(Some(&value("c0ffee"))), Ok(()));

    let other = Lease::parse(&value("beef"))
        .unwrap()
        .standing_while(|| false)
        .unwrap_err();
    assert!(other.contains("names another lease"), "{other}");

    let missing = check_admitted(None).unwrap_err();
    assert!(missing.contains("is not set"), "{missing}");
    assert!(check_admitted(Some(OsStr::new(""))).is_err());
    for malformed in [
        "2:3760:4096:1024:c0ffee:/x",
        "1:x:4096:1024:c0ffee:/x",
        "1:3760:4096:1024:c0ffee:relative/path",
        "1:3760:4096:4:c0ffee:/x",
        "1:3760:4096:1024::/x",
    ] {
        let refused = check_admitted(Some(OsStr::new(malformed))).unwrap_err();
        assert!(refused.contains("is not a lease"), "{malformed}: {refused}");
    }
    let gone = check_admitted(Some(OsStr::new(
        "1:3760:4096:1024:c0ffee:/nonexistent/seeddesk-lease",
    )))
    .unwrap_err();
    assert!(gone.contains("cannot be opened"), "{gone}");

    drop(requester);
    assert!(check_admitted(Some(&value("c0ffee"))).is_err());
    std::fs::remove_dir_all(&directory).unwrap();
}

/// Retries while a lease record is transiently cleared and rewritten during scheduler sampling so a
/// live sealed test is never mistaken for foreign.
#[test]
fn a_record_read_while_the_pool_rewrites_it_is_read_again_until_the_rewrite_lands() {
    let directory = tempfile_directory();
    let (path, requester) = lease_file(&directory, 4096, "c0ffee");
    hold(&requester, 3760);
    let lease = Lease::parse(&OsString::from(format!(
        "1:3760:4096:1024:c0ffee:{}",
        path.display()
    )))
    .unwrap();
    let full = std::fs::read(&path).unwrap();

    // Cleared, as `write_record` leaves it before the new payload lands.
    requester.write_all_at(&[0; 4], 4096).unwrap();
    let mut waits = 0;
    let answer = lease.standing_while(|| {
        waits += 1;
        requester.write_all_at(&full[4096..4100], 4096).unwrap();
        true
    });
    assert_eq!(answer, Ok(()));
    assert_eq!(waits, 1, "the landed record was not read again");

    // Torn: the old length over a payload half replaced carries no token.
    let length = u32::from_be_bytes(full[4096..4100].try_into().unwrap()) as usize;
    let payload = &full[4100..4100 + length];
    requester.write_all_at(&vec![b'x'; length], 4100).unwrap();
    let mut waits = 0;
    let answer = lease.standing_while(|| {
        waits += 1;
        requester.write_all_at(payload, 4100).unwrap();
        true
    });
    assert_eq!(answer, Ok(()));
    assert_eq!(waits, 1);

    requester.write_all_at(&[0; 4], 4096).unwrap();
    let mut requester = Some(requester);
    let ended = lease
        .standing_while(|| {
            drop(requester.take());
            true
        })
        .unwrap_err();
    assert!(ended.contains("nothing holds the lease"), "{ended}");
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_refusal_names_the_test_the_reason_and_every_way_through_the_scheduler() {
    let text = refusal(
        "frontend::tests::x",
        "SEEDDESK_TEST_WORKER_LEASE is not set",
    );
    for fragment in [
        "frontend::tests::x is a sealed test and requires admission by the scheduler",
        "SEEDDESK_TEST_WORKER_LEASE is not set",
        "./scripts/cargo.sh test",
        "make job ID=<job>",
        "REPEAT=<n>",
        "make check",
    ] {
        assert!(text.contains(fragment), "{fragment:?} missing from: {text}");
    }
    assert!(!text.contains("Pool"), "{text}");
}

use super::command::*;
use super::lifecycle_tests::helpers::{make_fifo, write_executable, write_file};
use crate::tests_prelude::*;
use seeddesk_core::lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode};
use seeddesk_core::spawner::{ChildValue, SlotRange};
use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;

/// The states a host can have SeedDesk's user-namespace entry in, as paths below `directory`: one
/// this account may run, with the text the host package installs, one it may not, and none.
fn namespace_entries(directory: &Path) -> [(&'static str, PathBuf); 3] {
    let shipped = b"#!/bin/sh\nexec \"$@\"\n";
    let usable = directory.join("usable-entry");
    write_executable(&usable, 0o755, shipped);
    let unusable = directory.join("unusable-entry");
    write_executable(&unusable, 0o644, shipped);
    [
        ("usable", usable),
        ("not executable", unusable),
        ("missing", directory.join("absent-entry")),
    ]
}

fn monitor_through(entry: &Path) -> Command {
    seeddesk_core::sandbox::namespace_command_at(entry, crate::PARENT_FENCE_SETPRIV)
}

#[test]
fn a_contained_command_starts_through_the_namespace_entry_only_where_it_is_usable() {
    let directory = tempfile::tempdir().unwrap();
    let names = |entry: &Path| {
        let contained = contained_by(
            monitor_through(entry),
            Command::new("/usr/bin/git").arg("status"),
            ProcView::Shared,
        );
        std::iter::once(contained.get_program())
            .chain(contained.get_args())
            .map(|name| name.to_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let [(_, usable), (_, unusable), (_, missing)] = namespace_entries(directory.path());
    let direct = names(&missing);
    assert_eq!(
        direct[..5],
        [
            "/usr/bin/setpriv",
            "--pdeathsig",
            "KILL",
            "--no-new-privs",
            "--"
        ]
    );
    assert_eq!(direct[direct.len() - 2..], ["/usr/bin/git", "status"]);
    assert_eq!(names(&unusable), direct);
    let through = names(&usable);
    assert_eq!(through[0], usable.to_str().unwrap());
    assert_eq!(
        through[1..],
        direct,
        "the entry changes nothing else, and runs before the parent-death signal is armed"
    );

    for entry in [&unusable, &missing] {
        let monitor = trusted_monitor(entry).unwrap();
        assert_eq!(monitor.get_program(), crate::PARENT_FENCE_SETPRIV);
    }
    // This account owns the fixture, so it could rewrite it.
    let refused = trusted_monitor(&usable).unwrap_err().to_string();
    assert!(
        refused.contains("usable-entry is not a trusted regular executable file"),
        "{refused}"
    );
}

#[test]
fn a_contained_command_is_the_same_however_its_monitor_starts() {
    use std::io::{BufRead, BufReader};
    use std::os::fd::AsFd;

    let directory = tempfile::tempdir().unwrap();
    let handed = directory.path().join("handed");
    write_file(&handed, b"handed over");
    let slot = SlotRange::TEST_DESCRIPTORS.slot(0).unwrap();
    for (state, entry) in namespace_entries(directory.path()) {
        let handed = File::open(&handed).unwrap();
        let mut command = Command::new("/usr/bin/python3");
        command.arg("-c").arg(format!(
            "import os, sys\n\
             status = dict(line.split(':', 1) for line in open('/proc/self/status'))\n\
             print(os.getpid() != 1, os.getppid(), os.getsid(0) == os.getpid(),\n\
             \x20     status['NoNewPrivs'].strip(), int(status['CapEff'], 16),\n\
             \x20     os.read({}, 64).decode(), flush=True)\n\
             sys.stdin.read()\n\
             sys.exit(37)",
            ChildValue::number(slot).render().to_str().unwrap()
        ));
        let contained = contained_by(monitor_through(&entry), &command, ProcView::Shared);
        let launch = contained_launch(&contained, &[], &[(handed.as_fd(), slot)]);
        let mut prepared = launch.prepare().unwrap();
        prepared
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0);
        let mut monitor = crate::register_sandbox_spawn(|| prepared.spawn()).unwrap();
        let mut described = String::new();
        BufReader::new(monitor.stdout.take().unwrap())
            .read_line(&mut described)
            .unwrap();
        // The command runs, so every program before `unshare` has handed the
        // spawned process on.
        let name = fs::read_to_string(format!("/proc/{}/comm", monitor.id()));
        drop(monitor.stdin.take());
        let status = wait_observed_child(&mut monitor).unwrap();
        assert_eq!(
            described, "True 1 True 1 0 handed over\n",
            "entry {state}: not PID 1, beneath the init, leading its session, with no_new_privs, \
             no capability and its descriptor"
        );
        assert_eq!(name.unwrap(), "unshare\n", "entry {state}");
        assert_eq!(status.code(), Some(37), "entry {state}");
    }
}

/// The host can be killed while a command is between fork and exec. A death
/// signal armed by setpriv after exec leaves that whole interval unfenced,
/// unless the parent is checked once the signal is armed. Once the command
/// runs, that signal alone ends it.
#[test]
fn an_auxiliary_command_never_outlives_its_parent_however_its_monitor_starts() {
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, AsRawFd, FromRawFd};
    use std::os::unix::net::UnixStream;

    const ROLE: &str = "SEEDDESK_TEST_AUXILIARY_PARENT_DEATH_FD";
    const ENTRY: &str = "SEEDDESK_TEST_AUXILIARY_PARENT_DEATH_ENTRY";
    const STDOUT: i32 = 1;
    const RUNNING: &str = "SEEDDESK_TEST_AUXILIARY_PARENT_DEATH_RUNNING";
    let slot = SlotRange::TEST_DESCRIPTORS.slot(0).unwrap();
    if let Some(descriptor) = std::env::var_os(ROLE) {
        let descriptor = descriptor.to_str().unwrap().parse::<i32>().unwrap();
        assert_eq!(
            descriptor,
            slot.number(),
            "the role finds its checkpoint at its slot"
        );
        // This endpoint was handed through this role's exec by the test.
        let mut checkpoint = unsafe { UnixStream::from_raw_fd(descriptor) };
        let running = std::env::var_os(RUNNING).is_some();
        let announced = if running { STDOUT } else { slot.number() };
        let mut command = Command::new("/usr/bin/python3");
        command.arg("-c").arg(format!(
            "import os, signal; os.write({announced}, b'x'); signal.pause()"
        ));
        let opened = [(checkpoint.as_fd(), slot)];
        let contained = std::env::var_os(ENTRY).map(|entry| {
            contained_by(
                monitor_through(Path::new(&entry)),
                &command,
                ProcView::Shared,
            )
        });
        let launch = match &contained {
            Some(contained) => contained_launch(contained, &[], &opened),
            None => isolated_auxiliary_launch(&command, &opened).unwrap(),
        };
        let mut prepared = launch.prepare().unwrap();
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(if running {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::null())
            .process_group(0);
        if !running {
            // Runs after the command's production preparation and before its
            // first exec, ahead of the spawner placing the command's
            // descriptors: publish the exact child, then hold it there until the
            // parent is killed. Only async-signal-safe syscalls run in this hook.
            unsafe {
                prepared.command().pre_exec(move || {
                    let evidence = libc::getpid();
                    let bytes = std::mem::size_of_val(&evidence);
                    let mut written = 0;
                    while written < bytes {
                        let count = libc::write(
                            descriptor,
                            (&evidence as *const libc::pid_t)
                                .cast::<u8>()
                                .add(written)
                                .cast(),
                            bytes - written,
                        );
                        if count < 0 {
                            let error = io::Error::last_os_error();
                            if error.kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            return Err(error);
                        }
                        if count == 0 {
                            return Err(io::Error::from_raw_os_error(libc::EPIPE));
                        }
                        written += count as usize;
                    }
                    let mut release = 0_u8;
                    loop {
                        if libc::read(descriptor, (&mut release as *mut u8).cast(), 1) >= 0 {
                            return Ok(());
                        }
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                });
            }
        }
        let mut child = crate::register_sandbox_spawn(|| prepared.spawn()).unwrap();
        drop(launch);
        if running {
            // The command holds the checkpoint too, until it dies.
            let mut started = [0_u8; 1];
            let mut output = child.stdout.take().unwrap();
            output.read_exact(&mut started).unwrap();
            checkpoint.write_all(&child.id().to_ne_bytes()).unwrap();
        }
        // Held before its exec, this parent dies while spawn waits for that
        // exec. The test then lets the child proceed: it must detect the lost
        // parent and exit before it builds the sandbox, let alone runs the
        // command in it.
        let status = child.wait().unwrap();
        drop(checkpoint);
        panic!("the checkpoint parent returned instead of being killed: {status}");
    }

    seeddesk_test_seal::seal_test!();
    struct OwnedParent {
        child: std::process::Child,
        monitor: Option<seeddesk_wait::Process>,
    }
    impl Drop for OwnedParent {
        fn drop(&mut self) {
            if let Some(monitor) = &self.monitor {
                // A pidfd signals only the child captured at the checkpoint.
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        monitor.as_fd().as_raw_fd(),
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0,
                    );
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    let test = std::thread::current().name().unwrap().to_owned();
    let directory = tempfile::tempdir().unwrap();
    let entries = namespace_entries(directory.path());
    let states = std::iter::once(("as this host has it", None))
        .chain(entries.iter().map(|(state, entry)| (*state, Some(entry))));
    for ((state, entry), running) in states.flat_map(|case| [(case, false), (case, true)]) {
        let (mut checkpoint, peer) = UnixStream::pair().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", &test, "--nocapture", "--test-threads=1"]);
        let mut launch = crate::inheriting_launch(&command);
        launch
            .env(ROLE, ChildValue::number(slot))
            .inherit(peer.as_fd(), slot);
        if let Some(entry) = entry {
            launch.env(ENTRY, entry);
        }
        if running {
            launch.env(RUNNING, "1");
        }
        let mut prepared = launch.prepare().unwrap();
        prepared
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let mut parent = OwnedParent {
            child: prepared.spawn().unwrap(),
            monitor: None,
        };
        drop(launch);
        drop(peer);
        let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
        assert!(
            seeddesk_wait::ready(&checkpoint, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            },)
            .unwrap()
        );
        let mut evidence = [0_u8; 4];
        checkpoint.read_exact(&mut evidence).unwrap();
        let child = u32::from_ne_bytes(evidence);
        parent.monitor = Some(seeddesk_wait::Process::pin(child).unwrap().unwrap());
        parent.child.kill().unwrap();
        assert!(!parent.child.wait().unwrap().success());
        if !running {
            checkpoint.write_all(b"r").unwrap();
        }
        assert!(
            seeddesk_wait::ready(&checkpoint, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            },)
            .unwrap()
        );
        let mut escaped = [0_u8; 1];
        assert_eq!(
            checkpoint.read(&mut escaped).unwrap(),
            0,
            "entry {state}, running {running}: the command outlived its spawning parent"
        );
        assert!(parent
            .monitor
            .as_ref()
            .unwrap()
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .unwrap());
    }
}

/// Forking from a 1.1 GB window (~20 spawns/s) triggered ~95,000 CoW page faults/s on the UI thread
/// (1/3 of its time waiting on its memory map).
/// Routine contained spawns must share the address space until exec (like posix_spawn) so page
/// tables stay untouched.
#[test]
fn routine_contained_commands_are_spawned_without_copying_the_spawners_memory() {
    const ROLE: &str = "SEEDDESK_TEST_CONTAINED_SPAWN_PAGE_FAULTS";
    const PAGES: usize = 4096;
    if std::env::var_os(ROLE).is_some() {
        // Alone in a process of its own, where no other test can fork beside
        // the measurement and write-protect these pages itself.
        for (spawn, fewest) in faults_rewriting_pages_after_contained_spawns(PAGES) {
            assert!(
                fewest < PAGES as u64 / 4,
                "after {spawn}, rewriting {PAGES} pages of the spawner's memory took {fewest} \
                 faults: the spawn copied its address space instead of sharing it until exec"
            );
        }
        return;
    }

    seeddesk_test_seal::seal_test!();
    let test = std::thread::current().name().unwrap().to_owned();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture", "--test-threads=1"])
        .env(ROLE, "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the measuring process failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn faults_rewriting_pages_after_contained_spawns(pages: usize) -> Vec<(&'static str, u64)> {
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    let length = pages * page;
    // SAFETY: a fresh private anonymous mapping, unmapped below and touched
    // only through `rewrite`.
    let memory = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(memory, libc::MAP_FAILED);
    // Ordinary pages only: a fork write-protects a huge page as one entry,
    // and one fault would then stand for hundreds of pages.
    assert_eq!(
        unsafe { libc::madvise(memory, length, libc::MADV_NOHUGEPAGE) },
        0
    );
    let rewrite = |value: u8| {
        for offset in (0..length).step_by(page) {
            // SAFETY: within the mapping made above.
            unsafe { std::ptr::write_volatile(memory.cast::<u8>().add(offset), value) };
        }
    };
    let this_threads_minor_faults = || {
        let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) },
            0
        );
        u64::try_from(usage.ru_minflt).unwrap()
    };
    rewrite(1);

    let read = || {
        command_stdout_with_timeout(
            &mut Command::new("/usr/bin/true"),
            "run a contained read",
            TEST_LOADED_PROCESS_DEADLINE,
        )
        .unwrap();
    };
    let check = || {
        run_quiet_command_with_timeout(
            &mut Command::new("/usr/bin/true"),
            "run a contained check",
            TEST_LOADED_PROCESS_DEADLINE,
        )
        .unwrap();
    };
    let spawns: [(&'static str, &dyn Fn()); 2] = [
        ("a contained read, as Git output is collected", &read),
        ("a contained check, as a Git status is asked", &check),
    ];
    let faults = spawns
        .into_iter()
        .map(|(spawn, run)| {
            // A fork write-protects every page each time, while anything
            // else that may fault a page here — the kernel sampling memory
            // for NUMA placement, say — comes and goes: the fewest faults of
            // a few rounds tell the two apart.
            let fewest = (2..5_u8)
                .map(|round| {
                    run();
                    let before = this_threads_minor_faults();
                    rewrite(round);
                    this_threads_minor_faults() - before
                })
                .min()
                .unwrap();
            (spawn, fewest)
        })
        .collect();
    // SAFETY: the mapping made above, no longer used.
    assert_eq!(unsafe { libc::munmap(memory, length) }, 0);
    faults
}

fn held_lease(directory: &Path) -> (HeldFlock, PathBuf) {
    let path = directory.join("lease");
    seeddesk_atomic_file::write(&path, b"").unwrap();
    let held = HeldFlock::acquire(
        File::open(&path).unwrap(),
        LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::WorkspaceRemoval,
    )
    .unwrap()
    .expect("nothing else holds a fresh lock");
    (held, path)
}

fn lease_claimable_now(path: &Path) -> bool {
    HeldFlock::acquire(
        File::open(path).unwrap(),
        LockMode::Exclusive,
        true,
        CrossProcessLockPurpose::WorkspaceRemoval,
    )
    .unwrap()
    .is_ok()
}

/// The share a bounded command took of its lease ends when the command has
/// been reaped, so the holder's drop afterwards ends the lock at once even
/// while a fork another thread made still carries a copy of it.
#[test]
fn a_lease_lent_to_a_bounded_command_unlocks_at_once_after_the_command_returns() {
    let temporary = tempfile::tempdir().unwrap();
    let (held, path) = held_lease(temporary.path());
    let output = bounded_command_output_with_descriptors(
        &mut Command::new("/bin/true"),
        "hold a lease and exit",
        TEST_LOADED_PROCESS_DEADLINE,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
        AuxiliaryDescriptors::leases(&[&held]),
    )
    .unwrap();
    assert!(output.status.success());

    let _carrier = ForkedDescriptorHolder::fork();
    drop(held);
    assert!(
        lease_claimable_now(&path),
        "the command's share outlived it, so the drop only closed the lock and the fork kept it"
    );
}

#[test]
fn a_spawned_child_ends_its_lease_shares_when_it_is_waited_for() {
    let temporary = tempfile::tempdir().unwrap();
    let (held, path) = held_lease(temporary.path());
    let mut child = spawn_bounded_command_with_descriptors(
        &Command::new("/bin/true"),
        "hold a lease and exit",
        false,
        AuxiliaryDescriptors::leases(&[&held]),
    )
    .unwrap();
    assert!(child.wait().unwrap().success());

    let _carrier = ForkedDescriptorHolder::fork();
    drop(held);
    assert!(
        lease_claimable_now(&path),
        "the reaped child's share outlived it, so the drop only closed the lock and the fork kept it"
    );
}

#[test]
fn a_command_reads_its_whole_request_from_a_pipe_no_process_list_shows() {
    let temporary = tempfile::tempdir().unwrap();
    let executable = temporary.path().join("echo-stdin");
    write_executable(&executable, 0o755, "#!/bin/sh\nexec cat\n");

    let answer = command_stdout_with_input(
        &mut Command::new(&executable),
        "echo its request back",
        b"the whole request\n",
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap();

    assert_eq!(answer, "the whole request\n");
}

#[test]
fn a_command_that_never_reads_stdin_is_killed_at_the_shared_deadline() {
    let started = seeddesk_test_seal::hang_guard::now();
    let error = command_stdout_with_input(
        Command::new("/bin/sh").arg("-c").arg("sleep infinity"),
        "ignore a pipe-filling request",
        &vec![b'x'; MAX_AUXILIARY_COMMAND_INPUT_BYTES],
        Duration::from_millis(150),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("timed out"));
    // The request's own budget grows with the host's load, so the bound that
    // proves the writer was released rather than joined has to grow with it.
    assert!(
        seeddesk_test_seal::hang_guard::since(started) < test_budget(Duration::from_secs(3)),
        "the input writer stayed blocked after the process group died"
    );
}

#[test]
fn oversized_command_input_is_refused_without_starting_an_unbounded_writer() {
    let temporary = tempfile::tempdir().unwrap();
    // Starting this command would fail with NotFound. The input-limit error
    // therefore proves rejection preceded spawning, without a speed limit.
    let mut command = Command::new(temporary.path().join("must-not-exist"));
    let error = command_stdout_with_input(
        &mut command,
        "reject an oversized request",
        &vec![b'x'; MAX_AUXILIARY_COMMAND_INPUT_BYTES + 1],
        Duration::from_secs(30),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("command-input limit"));
}

#[test]
fn bounded_commands_drain_stdout_and_stderr_without_pipe_deadlock() {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(
        "head -c 262144 /dev/zero | tr '\\000' o; \
         head -c 262144 /dev/zero | tr '\\000' e >&2",
    );
    command.stdin(Stdio::null());
    let output = bounded_command_output(
        &mut command,
        "emit more than both pipe capacities",
        TEST_LOADED_PROCESS_DEADLINE,
        512 * 1024,
    )
    .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout.len(), 262_144);
    assert_eq!(output.stderr.len(), 262_144);
}

#[test]
fn bounded_commands_reject_output_growth_after_draining_the_process() {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("head -c 131072 /dev/zero")
        .stdin(Stdio::null());
    let error = bounded_command_output(
        &mut command,
        "emit excessive output",
        TEST_LOADED_PROCESS_DEADLINE,
        1024,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("more than 1024 bytes"),
        "{error:#}"
    );
}

#[test]
fn bounded_command_reader_stops_even_when_an_escaped_session_keeps_flooding() {
    let temporary = tempfile::tempdir().unwrap();
    let escaped_lock = temporary.path().join("escaped.lock");
    let escaped_ready = temporary.path().join("escaped.ready");
    let escaped_lifetime_seconds = TEST_LOADED_PROCESS_DEADLINE.as_secs() * 3;
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(format!(
            "setsid /bin/sh -c 'exec 9>\"$1\"; flock -x 9; echo ready >\"$2\"; \
             exec timeout {escaped_lifetime_seconds} yes escaped-output' sh \"$1\" \"$2\" & \
             while [ ! -s \"$2\" ]; do :; done" // atomic-write: exempt a lock file, and a ready file tested only for being non-empty
        ))
        .arg("sh")
        .arg(&escaped_lock)
        .arg(&escaped_ready)
        .stdin(Stdio::null());
    let started = seeddesk_test_seal::hang_guard::now();
    let description = "exit while an escaped session floods stdout";
    let maximum_stdout = 128 * 1024 * 1024;
    let result = bounded_command_output(
        &mut command,
        description,
        TEST_LOADED_PROCESS_DEADLINE,
        maximum_stdout,
    );

    // Scheduling determines whether this unbounded producer reaches the
    // retention ceiling before its leader exits. Both outcomes still prove
    // cancellation below; a timeout or any other error remains a failure.
    assert!(
        result.is_ok()
            || result.as_ref().is_err_and(|error| {
                error.to_string()
                    == format!("{description} returned more than {maximum_stdout} bytes on stdout")
            }),
        "{result:?}"
    );
    // The producer outlives this loaded-machine deadline, so a read loop
    // that actually joins it cannot satisfy the bound.
    assert!(
        seeddesk_test_seal::hang_guard::since(started) < TEST_LOADED_PROCESS_DEADLINE,
        "a successful read loop ignored command cancellation"
    );
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    assert!(
        seeddesk_wait::lock_free(&escaped_lock, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap(),
        "the bounded command's PID namespace leaked a lock-holding setsid descendant"
    );
}

/// Timeout is stretched at the chokepoint by host contention so ordinary slowness does not fail the
/// bound.
/// The fixture's descendant never exits on its own, so joining it fails both this bound and the
/// lock-release wait.
fn descendant_fixture_budget() -> Duration {
    test_budget(TEST_LOADED_PROCESS_DEADLINE)
}

/// Temporary lock file + readiness FIFO for tests that spawn a descendant
/// holding an exclusive `flock`. The child and test meet on the FIFO so
/// neither looks for a file on a timer.
struct DescendantFixture {
    temporary: TempDir,
    lock: PathBuf,
    ready: PathBuf,
}

impl DescendantFixture {
    #[track_caller]
    fn new(lock_name: &str, ready_name: &str) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let lock = temporary.path().join(lock_name);
        let ready = temporary.path().join(ready_name);
        make_fifo(&ready);
        Self {
            temporary,
            lock,
            ready,
        }
    }

    fn sh(&self, script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(script)
            .arg("sh")
            .arg(&self.lock)
            .arg(&self.ready);
        command
    }
}

#[test]
fn bounded_commands_kill_pipe_holding_descendants_after_the_leader_exits() {
    let fixture = DescendantFixture::new("pipe-holder.lock", "pipe-holder.ready");
    let budget = descendant_fixture_budget();
    let started = seeddesk_test_seal::hang_guard::now();
    let mut command = fixture.sh(
        "/bin/sh -c 'exec 9>\"$1\"; flock -x 9; echo ready >\"$2\"; \
         exec sleep infinity' sh \"$1\" \"$2\" & \
         read ready <\"$2\"; exit 0", // atomic-write: exempt a lock file, and a FIFO
    );
    command.stdin(Stdio::null());
    let output = bounded_command_output(
        &mut command,
        "exit with a pipe-holding descendant",
        TEST_LOADED_PROCESS_DEADLINE,
        1024,
    )
    .unwrap();
    // The leader's own exit status is what proves the command waited for the
    // leader; its descendant never ends by itself, so waiting for it cannot
    // satisfy either oracle.
    assert!(output.status.success());
    assert!(seeddesk_test_seal::hang_guard::since(started) < budget);
    assert_descendant_lock_released(&fixture.lock, budget);
}

fn assert_descendant_lock_released(path: &Path, budget: Duration) {
    let deadline = seeddesk_test_seal::hang_guard::deadline(budget);
    assert!(
        seeddesk_wait::lock_free(path, &|| seeddesk_test_seal::hang_guard::remaining(
            deadline
        ))
        .unwrap(),
        "a completed command leaked its lock-holding descendant"
    );
}

#[test]
fn quiet_commands_kill_setsid_descendants_and_preserve_predicate_status() {
    let fixture = DescendantFixture::new("quiet-escaped.lock", "quiet-escaped.ready");
    let budget = descendant_fixture_budget();
    let mut command = fixture.sh(
        "setsid /bin/sh -c 'exec 9>\"$1\"; flock -x 9; echo ready >\"$2\"; \
         exec sleep infinity' sh \"$1\" \"$2\" & \
         read ready <\"$2\"; exit 1", // atomic-write: exempt a lock file, and a FIFO
    );
    let started = seeddesk_test_seal::hang_guard::now();
    let status = quiet_command_status_with_timeout(
        &mut command,
        "quiet predicate with escaped session",
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap();
    // The predicate's own status proves it was waited for. Its descendant
    // never ends by itself, so returning inside the bound still proves the
    // predicate did not join it.
    assert_eq!(status.code(), Some(1));
    assert!(seeddesk_test_seal::hang_guard::since(started) < budget);
    // The kill is sent before the predicate returns, but kernel teardown closes the descendant's fd
    // asynchronously on loaded hosts; an escaped descendant outlives both waits combined.
    assert_descendant_lock_released(&fixture.lock, budget);
}

#[test]
fn bounded_commands_do_not_join_pipes_held_by_a_new_session() {
    let started = seeddesk_test_seal::hang_guard::now();
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("/usr/bin/setsid /bin/sh -c 'sleep infinity' & exit 0")
        .stdin(Stdio::null());
    let output = bounded_command_output(
        &mut command,
        "exit after a pipe holder escapes the process group",
        TEST_LOADED_PROCESS_DEADLINE,
        1024,
    )
    .unwrap();
    assert!(output.status.success());
    // The escaped child lives three times longer than the shared loaded
    // process budget. Returning inside that budget proves the readers did
    // not join it without making one idle-host second part of the contract.
    assert!(
        seeddesk_test_seal::hang_guard::since(started) < TEST_LOADED_PROCESS_DEADLINE,
        "joining a pipe reader waited for a setsid descendant"
    );
}

#[test]
fn bounded_command_input_does_not_join_a_new_session_holding_stdin() {
    let started = seeddesk_test_seal::hang_guard::now();
    let budget = descendant_fixture_budget();
    let _error = command_stdout_with_input(
        Command::new("/bin/sh")
            .arg("-c")
            .arg("/usr/bin/setsid /bin/sh -c 'sleep infinity' <&0 & exit 0"),
        "exit after a stdin holder escapes the process group",
        &vec![b'x'; MAX_AUXILIARY_COMMAND_INPUT_BYTES],
        Duration::from_secs(10),
    )
    .unwrap_err();
    // The 10s call timeout and loaded budget both scale at the chokepoint with host contention
    // (timeout stays inside budget).
    // The pipe holder outlives the budget 3x, so joining the writer still fails the bound.
    assert!(
        seeddesk_test_seal::hang_guard::since(started) < budget,
        "joining the input writer waited for a setsid descendant"
    );
}

/// Auxiliary commands create a PID namespace but never a mount namespace, which takes the kernel's
/// host-wide mount lock (held for seconds when other checkouts start thousands of sandboxes).
/// Checking kernel namespace IDs verifies this exactly without timing.
#[test]
fn an_auxiliary_command_shares_this_mount_namespace_and_owns_a_pid_namespace() {
    let inside = command_stdout_with_timeout(
        Command::new("/usr/bin/readlink")
            .arg("/proc/self/ns/mnt")
            .arg("/proc/self/ns/pid")
            .arg("/proc/self/ns/user"),
        "name the namespaces a contained command runs in",
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap();
    let inside = inside.lines().collect::<Vec<_>>();
    let outside = |namespace: &str| {
        fs::read_link(format!("/proc/self/ns/{namespace}"))
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(inside.len(), 3, "{inside:?}");
    assert_eq!(
        inside[0],
        outside("mnt"),
        "a contained command must not pay for a mount namespace of its own"
    );
    assert_ne!(
        inside[1],
        outside("pid"),
        "a contained command must own the PID namespace its descendants die with"
    );
    assert_ne!(
        inside[2],
        outside("user"),
        "an ordinary user makes that PID namespace through a user namespace of its own"
    );
}

/// Commands creating nested PID namespaces need their own /proc so Bubblewrap's /proc/<child>/ns
/// lookup and inherited /proc/self/fd bundle paths resolve.
/// Using the Mutator's /proc failed Try this version with "open /proc/<child>/ns/ns failed".
#[test]
fn a_command_given_its_own_proc_finds_itself_there_by_its_own_pid() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("handed");
    write_file(&path, b"handed over\n");
    let handed = File::open(&path).unwrap();
    let slot = SlotRange::BOUND_FILES.slot(0).unwrap();
    use std::os::fd::AsFd;
    let answer = command_stdout_with_own_proc(
        Command::new("/bin/sh").arg("-c").arg(format!(
            "read -r listed _ </proc/self/stat; \
             read -r handed <{}; \
             printf '%s %s %s\\n' \"$$\" \"$listed\" \"$handed\"",
            ChildValue::path(slot).render().to_str().unwrap()
        )),
        "find a contained command in its own /proc",
        TEST_LOADED_PROCESS_DEADLINE,
        AuxiliaryDescriptors::opened(&[(handed.as_fd(), slot)]),
    )
    .unwrap();
    let fields = answer.split_whitespace().collect::<Vec<_>>();
    let [pid, listed, ..] = fields[..] else {
        panic!("unexpected description of the command: {answer}");
    };
    assert_eq!(
        listed, pid,
        "the command's /proc must list the PIDs of its own namespace: {answer}"
    );
    assert_eq!(
        fields[2..],
        ["handed", "over"],
        "a descriptor handed to the command must resolve through its /proc/self/fd: {answer}"
    );
}

/// Contained commands must run beneath namespace init (never as PID 1), in their own session,
/// without setuid/file-cap privileges.
/// Running as PID 1 makes children treat PPID 1 as orphaned (blocking Git in the merge manager).
#[test]
fn an_auxiliary_command_runs_beneath_its_namespace_init_in_a_session_of_its_own() {
    let answer = command_stdout_with_timeout(
        Command::new("/bin/sh").arg("-c").arg(
            // The shell reads its own `stat` with a builtin: a `cut` would
            // read the `cut`'s. That `/proc` is the Mutator's, so it spells
            // the shell's PID and session in the outer namespace, where a
            // session leader's two are equal; `$$` is its PID inside.
            "read -r stat </proc/self/stat; set -- $stat; \
             printf '%s %s %s\\n' \"$$\" \"$PPID\" \"$(test \"$1\" = \"$6\" && echo leader)\"; \
             /bin/sh -c 'echo \"$PPID\"'; \
             grep -E '^(NoNewPrivs|CapEff):' /proc/self/status",
        ),
        "describe a contained command's own process",
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap();
    let mut lines = answer.lines();
    let own = lines.next().unwrap_or_default();
    let [pid, parent, leader] = own.split(' ').collect::<Vec<_>>()[..] else {
        panic!("unexpected description of the command: {answer}");
    };
    assert_ne!(
        pid, "1",
        "the command must never be its namespace's init: {answer}"
    );
    assert_eq!(
        parent, "1",
        "the command runs directly beneath that init: {answer}"
    );
    assert_eq!(
        leader, "leader",
        "the command leads its own session: {answer}"
    );
    assert_eq!(
        lines.next(),
        Some(pid),
        "a child of the command sees the command as its parent: {answer}"
    );
    let rest = lines.collect::<Vec<_>>().join("\n");
    assert!(rest.contains("NoNewPrivs:\t1"), "{rest}");
    assert!(rest.contains("CapEff:\t0000000000000000"), "{rest}");
}

/// The init a contained command runs beneath answers the command's own exit
/// status, which predicates such as `git merge-base --is-ancestor` are read by.
#[test]
fn an_auxiliary_commands_exit_status_reaches_its_caller() {
    for (script, expected) in [
        ("exit 0", Some(0)),
        ("exit 1", Some(1)),
        ("exit 7", Some(7)),
    ] {
        let output = bounded_command_output(
            Command::new("/bin/sh").arg("-c").arg(script),
            "answer a chosen exit status",
            TEST_LOADED_PROCESS_DEADLINE,
            1024,
        )
        .unwrap();
        assert_eq!(output.status.code(), expected, "{script}");
    }
}

/// Namespace init must reap Bubblewrap orphans and keep waiting for the command; treating the first
/// child exit as the command failed Try this version with "setsid: wait".
/// The command waits until init reaps the orphan, forcing the orphan to exit first.
#[test]
fn an_orphan_exiting_before_an_auxiliary_command_is_reaped_without_ending_it() {
    let output = bounded_command_output(
        Command::new("/bin/sh").arg("-c").arg(concat!(
            "orphan=$(/bin/sh -c '/bin/true & echo \"$!\"')\n",
            // sleep: exempt nothing announces a process's reaping to a third
            // process; only the init that reaps the orphan knows of it
            "while kill -0 \"$orphan\" 2>/dev/null; do sleep 0.01; done\n",
            "echo finished; exit 7\n",
        )),
        "outlive an orphan the namespace's init reaps",
        TEST_LOADED_PROCESS_DEADLINE,
        1024,
    )
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.stdout, b"finished\n", "{stderr}");
    assert_eq!(output.status.code(), Some(7), "{stderr}");
}

#[test]
fn a_killed_command_takes_its_setsid_descendant_with_it() {
    let fixture = DescendantFixture::new("killed-escaped.lock", "killed-escaped.ready");
    let budget = descendant_fixture_budget();
    let command = fixture.sh(
        "setsid /bin/sh -c 'exec 9>\"$1\"; flock -x 9; echo ready >\"$2\"; \
         exec sleep infinity' sh \"$1\" \"$2\" & exec sleep infinity", // atomic-write: exempt a lock file, and a FIFO
    );
    let mut child = spawn_bounded_command_with_descriptors(
        &command,
        "outlive its caller beside an escaped session",
        false,
        AuxiliaryDescriptors::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(&fixture.ready).unwrap(),
        b"ready\n",
        "the escaped session never took its lock"
    );
    // The same kill a command's deadline delivers.
    child.terminate();
    // The escaped session never ends by itself, so only that kill can
    // release its lock inside this wait.
    assert_descendant_lock_released(&fixture.lock, budget);
}

#[test]
fn capture_mode_drains_both_ceilings_and_keeps_truncation_as_evidence() {
    let output = capture_command_with_input(
        Command::new("/bin/sh").arg("-c").arg("cat; printf abc >&2"),
        "capture a complete piped request",
        &vec![b'x'; MAX_AUXILIARY_COMMAND_INPUT_BYTES + 1],
        CommandCapturePolicy {
            watchdog: BOUNDED_COMMAND,
            timeout: TEST_LOADED_PROCESS_DEADLINE,
            stdout_limit: 7,
            stderr_limit: 2,
        },
        AuxiliaryDescriptors::default(),
        || Ok(()),
    )
    .unwrap();
    assert!(output.output.status.success());
    assert_eq!(output.output.stdout, b"xxxxxxx");
    assert_eq!(output.output.stderr, b"ab");
    assert!(output.stdout_truncated && output.stderr_truncated);
}

fn capture_stops_a_started_descendant(timeout: bool) {
    let fixture = DescendantFixture::new("descendant.lock", "ready");
    let clock = seeddesk_core::clock::harness::HarnessClock::install(fixture.temporary.path());
    clock.opt_in_watchdog(BOUNDED_COMMAND);
    let command = fixture.sh(
        r#"/usr/bin/setsid /bin/sh -c 'exec 9>"$1"; flock -x 9;
         printf phase-before-wait >&2;
         printf ready >"$2"; exec sleep infinity' sh "$1" "$2" <&0 &
         exec sleep infinity"#, // atomic-write: exempt a lock file and a readiness FIFO
    );
    let error = capture_command_with_input(
        &command,
        "cancel a helper retaining every pipe",
        &vec![b'x'; MAX_AUXILIARY_COMMAND_INPUT_BYTES],
        CommandCapturePolicy {
            watchdog: BOUNDED_COMMAND,
            timeout: Duration::from_secs(1),
            stdout_limit: 1024,
            stderr_limit: 5,
        },
        AuxiliaryDescriptors::default(),
        || {
            assert_eq!(fs::read(&fixture.ready).unwrap(), b"ready");
            if timeout {
                clock.advance(Duration::from_secs(2));
                Ok(())
            } else {
                bail!("explicit cancellation")
            }
        },
    )
    .err()
    .expect("the contained helper cannot finish naturally");
    assert!(format!("{error:#}").contains(if timeout {
        "did not finish"
    } else {
        "explicit cancellation"
    }));
    let captured = error.downcast_ref::<CommandCaptureFailure>().unwrap();
    let (stderr, truncated) = captured.stderr.as_ref().unwrap();
    assert_eq!(stderr, b"phase");
    assert!(*truncated, "a capped failure must preserve its truncation");
    // No speed threshold: the readiness receipt orders cancellation after
    // the descendant started. The central hang guard catches a stranded join.
    assert_descendant_lock_released(&fixture.lock, TEST_LOADED_PROCESS_DEADLINE);
}

#[test]
fn capture_timeout_interrupts_writers_and_readers_retained_by_descendants() {
    capture_stops_a_started_descendant(true);
}

#[test]
fn capture_cancellation_interrupts_writers_and_readers_retained_by_descendants() {
    capture_stops_a_started_descendant(false);
}

#[test]
fn shared_observation_cancellation_reaps_its_command_and_descendants() {
    use std::io::Read;
    seeddesk_test_seal::seal_test!();
    let fixture = DescendantFixture::new("descendant.lock", "ready");
    let cancellation = std::sync::Arc::new(seeddesk_wait::Flag::new().unwrap());
    let child_cancellation = std::sync::Arc::clone(&cancellation);
    let mut command = fixture.sh(
        r#"exec 9>"$1"; flock -x 9; sleep infinity & printf ready >"$2"; wait"#, // atomic-write: exempt the lock has no published contents and readiness is streamed through a FIFO
    );
    let worker = std::thread::spawn(move || {
        command_stdout_until(
            &mut command,
            "observe a held branch helper",
            BOUNDED_COMMAND,
            BOUNDED_COMMAND.deadline(Duration::from_secs(120)),
            child_cancellation,
        )
    });
    let mut announced = [0; 5];
    std::fs::File::open(&fixture.ready)
        .unwrap()
        .read_exact(&mut announced)
        .unwrap();
    assert_eq!(&announced, b"ready");
    cancellation.raise();
    assert!(worker.join().unwrap().is_err());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fixture.lock)
        .unwrap();
    let _released = HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::WorkspaceRemoval,
    )
    .unwrap()
    .unwrap();
}

#[test]
fn stdin_line_batches_splits_at_the_input_limit_without_dropping_items() {
    assert!(stdin_line_batches::<&str>(&[]).unwrap().is_empty());
    let oid = "a".repeat(40);
    let count = (MAX_AUXILIARY_COMMAND_INPUT_BYTES / (oid.len() + 1)) + 5;
    let items: Vec<String> = (0..count).map(|_| oid.clone()).collect();
    let batches = stdin_line_batches(&items).unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].0.start, 0);
    assert_eq!(batches[0].0.end, batches[1].0.start);
    assert_eq!(batches[1].0.end, count);
    for (range, encoded) in &batches {
        assert!(encoded.len() <= MAX_AUXILIARY_COMMAND_INPUT_BYTES);
        assert_eq!(encoded.lines().count(), range.len());
    }
    let oversized = vec!["x".repeat(MAX_AUXILIARY_COMMAND_INPUT_BYTES)];
    assert!(stdin_line_batches(&oversized).is_err());
}

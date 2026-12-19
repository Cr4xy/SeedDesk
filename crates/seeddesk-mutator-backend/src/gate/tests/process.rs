use super::*;
use crate::{
    gate::GateInspector,
    vm_bridge::{VmPortalOutcome, VmPortalReply},
};

/// Whether a sandbox descendant still holds the `flock` it took on `lock`.
///
/// This probes a descendant's liveness rather than holding a lock, which is
/// why it offers the lock directly instead of through `HeldFlock`: a probe
/// that wins unlocks the description at once.
#[allow(clippy::disallowed_methods)] // liveness probe of a descendant's lock
fn descendant_holds(lock: &impl AsRawFd) -> bool {
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return true;
    }
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
    false
}

fn await_gone(path: &Path, bound: &impl seeddesk_wait::Bound) -> bool {
    let Some(parent) = path.parent() else {
        return !path.exists();
    };
    match seeddesk_wait::Changes::of(parent) {
        Ok(changes) => changes.wait_until(bound, || !path.exists()).unwrap(),
        // A directory that is gone took the path with it.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => panic!("watch {}: {error}", parent.display()),
    }
}

#[track_caller]
fn run_shell_cleanup(args: &[&str]) -> std::process::Output {
    let mut command = Command::new("/bin/sh");
    command.args(args);
    let stop = seeddesk_wait::Flag::new().unwrap();
    let attention = seeddesk_wait::Wake::new().unwrap();
    SandboxCommand::from(command)
        .supervised_cleanup_output(&stop, &attention, || false)
        .unwrap()
}

#[track_caller]
fn read_until_stdout_marker(stream: &mut UnixStream, deadline: Instant, marker: &[u8], what: &str) {
    loop {
        assert!(!seeddesk_test_seal::hang_guard::passed(deadline), "{what}");
        stream
            .set_read_timeout(Some(
                deadline.saturating_duration_since(seeddesk_test_seal::hang_guard::now()),
            ))
            .unwrap();
        let mut header = [0_u8; 5];
        stream.read_exact(&mut header).unwrap();
        let length = usize::try_from(u32::from_be_bytes(header[1..].try_into().unwrap())).unwrap();
        let mut payload = vec![0_u8; length];
        stream.read_exact(&mut payload).unwrap();
        if header[0] == BUILD_FRAME_STDOUT
            && payload.windows(marker.len()).any(|window| window == marker)
        {
            break;
        }
    }
}

#[track_caller]
fn assert_descendant_reaped_without_proof(
    lock_path: &Path,
    workspace: &ChatWorkspace,
    broker: &ChatBuildBroker,
    deadline: Instant,
    lock_message: &str,
    proof_message: &str,
) {
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(
        seeddesk_wait::lock_free(lock_path, &bound).unwrap(),
        "{lock_message}"
    );
    assert!(
        await_gone(&workspace.build_proof_path, &bound),
        "{proof_message}"
    );
    assert!(broker.build_state().attestation.is_none());
}

#[test]
fn cleanup_output_preserves_small_binary_streams_and_exit_status() {
    let output = run_shell_cleanup(&[
        "-c",
        "printf '\\377\\000out'; printf '\\200err' >&2; exit 23",
    ]);
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(output.stdout, b"\xff\0out");
    assert_eq!(output.stderr, b"\x80err");
}

#[test]
fn cleanup_output_drains_both_full_pipes_and_marks_only_omitted_diagnostics() {
    let produced = CLEANUP_OUTPUT_TAIL_BYTES * 4;
    let produced_str = produced.to_string();
    let output = run_shell_cleanup(&[
        "-c",
        "(head -c \"$1\" /dev/zero; printf stdout-end) & head -c \"$1\" /dev/zero >&2; printf stderr-end >&2; wait; exit 29",
        "cleanup-output-fixture",
        &produced_str,
    ]);
    assert_eq!(output.status.code(), Some(29));
    for (bytes, suffix) in [
        (&output.stdout, b"stdout-end"),
        (&output.stderr, b"stderr-end"),
    ] {
        let omitted = produced + suffix.len() - CLEANUP_OUTPUT_TAIL_BYTES;
        let marker = format!("[cleanup output omitted {omitted} earlier bytes]\n");
        let mut expected = marker.into_bytes();
        expected.resize(expected.len() + CLEANUP_OUTPUT_TAIL_BYTES - suffix.len(), 0);
        expected.extend(suffix);
        assert_eq!(bytes, &expected);
    }
}

#[test]
fn complete_supervised_replies_are_not_limited_by_cleanup_retention() {
    let produced = CLEANUP_OUTPUT_TAIL_BYTES * 2;
    let mut command = Command::new("/usr/bin/head");
    command.args(["-c", &produced.to_string(), "/dev/zero"]);
    let output = SandboxCommand::from(command).supervised_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, vec![0; produced]);
    assert!(output.stderr.is_empty());
}

#[test]
fn cleanup_output_stops_descendants_before_reaping_its_completed_leader() {
    let output = run_shell_cleanup(&["-c", "sleep infinity & printf '%s\\n' \"$!\"; exit 7"]);
    assert_eq!(output.status.code(), Some(7));
    let descendant = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .parse::<i32>()
        .unwrap();
    assert!(wait_until_gone(descendant));
}

#[test]
fn cleanup_output_still_runs_after_the_build_was_cancelled_or_stopped() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "printf reclaimed; printf checked >&2"]);
    let stop = seeddesk_wait::Flag::new().unwrap();
    stop.raise();
    let attention = seeddesk_wait::Wake::new().unwrap();
    let output = SandboxCommand::from(command)
        .supervised_cleanup_output(&stop, &attention, || true)
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"reclaimed");
    assert_eq!(output.stderr, b"checked");
}

#[test]
fn cleanup_output_wakes_on_new_stop_or_cancellation_and_stops_its_tree() {
    for stopping in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let ready = temporary.path().join("ready");
        let changes = seeddesk_wait::Changes::of(temporary.path()).unwrap();
        let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
        let attention = Arc::new(seeddesk_wait::Wake::new().unwrap());
        let cancellation = Arc::new(AtomicBool::new(false));
        let capturing = {
            let stop = Arc::clone(&stop);
            let attention = Arc::clone(&attention);
            let cancellation = Arc::clone(&cancellation);
            let ready = ready.clone();
            thread::spawn(move || {
                let mut command = Command::new("/bin/sh");
                command.args([
                    "-c",
                    "sleep infinity & printf '%s %s\\n' \"$$\" \"$!\" >\"$1.tmp\"; mv \"$1.tmp\" \"$1\"; wait",
                    "cleanup-cancellation-fixture",
                    ready.to_str().unwrap(),
                ]);
                SandboxCommand::from(command).supervised_cleanup_output(&stop, &attention, || {
                    cancellation.load(Ordering::Acquire)
                })
            })
        };
        let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
        let became_ready = changes
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                || ready.exists(),
            )
            .unwrap();
        if stopping || !became_ready {
            stop.raise();
        } else {
            cancellation.store(true, Ordering::Release);
            attention.wake().unwrap();
        }
        let error = capturing.join().unwrap().unwrap_err();
        assert!(
            became_ready,
            "cleanup never reached its cancellation checkpoint"
        );
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
        let pids = fs::read_to_string(&ready).unwrap();
        for pid in pids.split_whitespace() {
            assert!(wait_until_gone(pid.parse().unwrap()));
        }
    }
}

#[test]
fn cancelled_build_output_pump_drains_queued_bytes_without_waiting_for_an_open_writer() {
    let (mut producer, reader) = UnixStream::pair().unwrap();
    producer.write_all(b"trailing build output\n").unwrap();
    let (relay, mut consumer) = UnixStream::pair().unwrap();
    consumer
        .set_read_timeout(Some(test_budget(Duration::from_secs(2))))
        .unwrap();
    let connected = Arc::new(AtomicBool::new(true));
    let cancellation = Arc::new(seeddesk_wait::Flag::new().unwrap());
    cancellation.raise();
    let relay = Arc::new(Mutex::new(relay));

    let pump = spawn_build_output_pump(
        reader,
        BUILD_FRAME_STDOUT,
        BuildOutputRelay {
            writer: Arc::clone(&relay),
            connected: Arc::clone(&connected),
            detached: Arc::new(AtomicBool::new(false)),
            client_disconnected: Arc::new(AtomicBool::new(false)),
        },
        Arc::clone(&cancellation),
        RetainedBuildOutput {
            tail: Arc::new(Mutex::new(crate::gate::BuildOutput::default())),
            log: None,
            host_unusable: Arc::new(AtomicBool::new(false)),
        },
    )
    .unwrap();
    pump.join().unwrap();
    // Joining while producer is still held proves the pump did not await
    // EOF, regardless of how long this test thread was descheduled.
    assert!(connected.load(Ordering::Acquire));

    let mut header = [0_u8; 5];
    consumer.read_exact(&mut header).unwrap();
    assert_eq!(header[0], BUILD_FRAME_STDOUT);
    let length = usize::try_from(u32::from_be_bytes(header[1..].try_into().unwrap())).unwrap();
    let mut payload = vec![0_u8; length];
    consumer.read_exact(&mut payload).unwrap();
    assert_eq!(payload, b"trailing build output\n");

    drop(producer);
    drop(relay);
}

#[test]
fn unparked_build_survives_client_disconnect_and_cancel_gate_reaps_descendant() {
    let (_temporary, repository) = test_repository();
    install_fake_gate_script(
        &repository,
        "fake-detached-build.sh",
        r#"#!/bin/sh
set -eu
mkdir -p target
setsid sh -eu -c '
exec 9>target/detached.lock # atomic-write: exempt a lock file whose content nobody reads
flock -x 9
printf held >target/detached-ready # atomic-write: exempt never read; the test waits for the stdout line
mkfifo target/detached-ticks
printf "detached-ready\n"
index=0
while read tick; do
    printf "detached-alive %s\n" "$index"
    index=$((index + 1))
done <target/detached-ticks
' &
wait
"#,
        "check:\n\t./fake-detached-build.sh\n",
        "add detached build",
    );

    let workspace = ChatWorkspace::create(&repository, 48).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 48).unwrap();
    let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
    // Readiness spans three real local stages (Git, retained artifacts, sandbox), so it gets
    // `TEST_LOADED_PROCESS_DEADLINE * 3` across the whole wait loop rather than per-read timeouts
    // so a stalled fixture still fails.
    let readiness_budget = test_budget(TEST_LOADED_PROCESS_DEADLINE * 3);
    let ready_deadline = seeddesk_test_seal::hang_guard::deadline(readiness_budget);
    let mut stream = send_broker_request(
        &broker,
        BuildRequestKind::Acceptance,
        Some(readiness_budget),
    );
    read_until_stdout_marker(
        &mut stream,
        ready_deadline,
        b"detached-ready",
        "the detached fixture did not become ready",
    );

    let attempt = inspector
        .inspect(&crate::gate::GateInspectionRequest::default())
        .data["attempt_id"]
        .as_str()
        .expect("the unparked attempt must be inspectable")
        .to_owned();
    assert_eq!(
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data["broker_owns_wait"],
        false
    );

    fn latest_index(inspector: &GateInspector) -> Option<u64> {
        inspector
            .inspect(&crate::gate::GateInspectionRequest::PROCESSES)
            .data["output_tail"]
            .as_str()?
            .rsplit("detached-alive ")
            .find_map(|rest| rest.split_whitespace().next()?.parse().ok())
    }

    let lock_path = workspace.path.join("target/detached.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    assert!(
        descendant_holds(&lock),
        "the detached descendant did not hold its proof lock"
    );
    let mut ticks = OpenOptions::new()
        .write(true)
        .open(workspace.path.join("target/detached-ticks"))
        .unwrap();
    let deadline =
        seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE));
    let mut tick_and_await = |index: u64, what: &str| {
        ticks.write_all(b"tick\n").unwrap();
        super::await_gate_activity(
            deadline,
            || {
                assert!(
                    descendant_holds(&lock),
                    "the unparked sandbox descendant was torn down when its client disconnected"
                );
                latest_index(&inspector).is_some_and(|latest| latest >= index)
            },
            || what.to_owned(),
        );
    };
    tick_and_await(
        0,
        "the unparked build reported no progress before disconnect",
    );

    // Dropping the unparked shell client transfers ownership to the broker
    // rather than killing the sandbox or dropping its output stream.
    drop(stream);
    for index in 1..=3 {
        tick_and_await(
            index,
            "the unparked build stopped advancing after its client disconnected",
        );
    }
    assert_eq!(
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data["broker_owns_wait"],
        true
    );

    // Explicit cancellation still reaps the escaped `setsid` descendant and
    // leaves no incomplete protected snapshot behind.
    assert_eq!(
        inspector.cancel(&attempt).outcome,
        VmPortalOutcome::Ok,
        "cancelling a client-disconnected attempt must still work"
    );
    assert_descendant_reaped_without_proof(
        &lock_path,
        &workspace,
        &broker,
        deadline,
        "detached sandbox descendant survived explicit cancellation",
        "cancelled build left its incomplete protected snapshot behind",
    );
    drop(broker);
    assert_cancelled_broker_timing(&workspace);
}

#[test]
fn archived_cleanup_subprocess_inherits_quiescence_across_frontend_death() {
    let (_temporary, store) = test_chat_store();
    let identity = "0000000000000000000000000000002f";
    store.write_chat_archived(identity, true).unwrap();
    let quiescence = store
        .claim_chat_quiescence(identity)
        .unwrap()
        .expect("cleanup owns the quiescent chat");
    let lifecycle = store
        .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .expect("cleanup owns the archive lifecycle");
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exec sleep infinity"]);
    // The child's handle keeps both claims' shares, so it outlives their drop.
    let mut child = spawn_bounded_command_with_descriptors(
        &command,
        "test archived cleanup",
        false,
        AuxiliaryDescriptors::leases(&[&quiescence._processes.file, &lifecycle.file]),
    )
    .unwrap();
    drop((quiescence, lifecycle));
    assert!(!child_exit_observed_without_reaping(&child).unwrap());
    assert!(
        store.claim_chat_quiescence(identity).unwrap().is_none(),
        "frontend death cannot expose a half-finished cleanup subprocess"
    );
    store
        .write_chat_archived(identity, false)
        .expect("Restore is stored while the old cleanup child still runs");
    assert!(
        store.archived_path(identity).exists() && store.archive_request_path(identity).exists(),
        "Restore cannot race the old cleanup child after its frontend exits: it waits as a request"
    );

    child.terminate();
    let deadline = test_deadline(Duration::from_secs(3));
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    // Both shares end at the child's reap, which nothing but a taker of each
    // lock hears.
    assert!(
        seeddesk_wait::lock_free(&store.process_lock_path(identity), &bound).unwrap(),
        "cleanup subprocess never released its inherited process fence"
    );
    drop(
        store
            .claim_chat_quiescence(identity)
            .unwrap()
            .expect("the process fence is free once the child is reaped"),
    );
    assert!(
        seeddesk_wait::lock_free(&store.workspace_lock_path(identity), &bound).unwrap(),
        "cleanup subprocess never released its inherited lifecycle claim"
    );
    assert!(store
        .settle_chat_archive_requests_if_free(identity)
        .unwrap());
    assert!(!store.archived_path(identity).exists());
    assert!(!store.read_chat_archived(identity));
}

/// A terminated child's lease shares go to the reaper with its PID and end
/// exactly when it is reaped: before that the child's leases survive their
/// holders' drop, and after it a holder's drop ends its lock at once even
/// while a fork carries a copy.
#[test]
// The shares are made here exactly as a terminated leased child hands them on.
#[allow(clippy::disallowed_methods)]
fn a_terminated_child_keeps_its_lease_shares_until_the_reaper_reaps_it() {
    use seeddesk_core::lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode};
    use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;

    let temporary = tempfile::tempdir().unwrap();
    let lock = |name: &str| {
        let path = temporary.path().join(name);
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
    };
    let claimable_now = |path: &Path| {
        HeldFlock::acquire(
            File::open(path).unwrap(),
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::WorkspaceRemoval,
        )
        .unwrap()
        .is_ok()
    };
    let (before_reaping, before_path) = lock("before-reaping");
    let (after_reaping, after_path) = lock("after-reaping");
    let child = Command::new("/bin/true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    let reaper = TerminatedChildReaper::default();
    reaper.pending.lock().unwrap().insert(
        pid,
        vec![
            before_reaping.share_with_child().1,
            after_reaping.share_with_child().1,
        ],
    );
    // Wait for the exit without consuming it, so the zombie is the reaper's.
    loop {
        let mut information = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let id = libc::id_t::try_from(pid).unwrap();
        if unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &mut information,
                libc::WEXITED | libc::WNOWAIT,
            )
        } == 0
        {
            break;
        }
        assert_eq!(
            io::Error::last_os_error().kind(),
            io::ErrorKind::Interrupted
        );
    }

    let _carrier = ForkedDescriptorHolder::fork();
    drop(before_reaping);
    assert!(
        !claimable_now(&before_path),
        "an unreaped child's share ended early, taking its lease away"
    );
    assert!(reap_terminated_children_nonblocking(&reaper, 1));
    drop(after_reaping);
    assert!(
        claimable_now(&after_path),
        "the reaped child's share outlived it, so the drop only closed the lock and the fork kept it"
    );
    drop(child);
}

#[test]
fn terminating_a_process_tree_takes_what_the_child_launched_with_it() {
    // The reported process deliberately outlives the shell that started
    // it, so only a signal to the whole group reaches it — which is
    // exactly the shape of an agent that left a build or a guest running.
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep infinity & echo $!; exec sleep infinity"])
        .process_group(0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reported = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut reported)
        .unwrap();
    let launched = reported.trim().parse::<i32>().unwrap();
    assert!(
        foreign_process_runs(launched),
        "the process the child launched must be running before it is stopped"
    );

    terminate_process_tree(&mut child);

    assert!(
        wait_until_gone(launched),
        "stopping a process must stop what it launched, not orphan it"
    );
}

#[test]
fn terminating_a_child_eventually_reaps_it() {
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg("exec sleep infinity")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id();
    let reaped = terminated_child_reaper_state().reaped.subscribe().unwrap();
    terminate_process_tree(&mut child);

    let process = PathBuf::from(format!("/proc/{pid}"));
    let deadline = test_deadline(Duration::from_secs(2));
    while process.exists() && !seeddesk_test_seal::hang_guard::passed(deadline) {
        seeddesk_wait::ready(&*reaped, seeddesk_wait::Interest::Readable, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap();
        reaped.clear().unwrap();
    }
    assert!(!process.exists(), "the background reaper left a zombie");
}

#[test]
fn terminating_a_child_transfers_reaping_without_consuming_its_exit() {
    let mut child = Command::new("/bin/sleep")
        .arg("infinity")
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    let process = seeddesk_wait::Process::of_child(&child).unwrap();
    let mut queued = None;
    // Hold the reaping handoff. The kernel must still offer the exit status
    // afterwards, even if the caller was descheduled for a long time.
    terminate_process_tree_with_reaper(&mut child, |pending| queued = Some(pending));
    assert_eq!(queued, Some(pid));
    let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
    assert!(
        process
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .unwrap(),
        "the killed child did not exit"
    );
    let mut information = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut information,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    assert_eq!(
        result, 0,
        "termination consumed the exit before its reaping handoff"
    );
    assert_eq!(
        unsafe { information.si_pid() },
        pid,
        "termination consumed the exit before its reaping handoff"
    );
    assert!(!child.wait().unwrap().success());
}

/// Parked counterpart to the unparked disconnect/cancel test (while another test covers lifecycle
/// results): verifies process ownership after disconnect by waiting for new sandbox output before
/// testing exact-attempt cancellation.
#[test]
fn adopted_build_survives_its_client_and_still_answers_cancellation() {
    let (_temporary, repository) = test_repository();
    install_fake_gate_script(
        &repository,
        "fake-parked-build.sh",
        r#"#!/bin/sh
set -eu
mkdir -p target
setsid sh -eu -c '
exec 9>target/parked.lock # atomic-write: exempt a lock file whose content nobody reads
flock -x 9
printf held >target/parked-ready # atomic-write: exempt never read; the test waits for the stdout line
mkfifo target/parked-ticks
printf "parked-ready\n"
index=0
while read tick; do
    printf "parked-alive %s\n" "$index"
    index=$((index + 1))
done <target/parked-ticks
' &
wait
"#,
        "check:\n\t./fake-parked-build.sh\n",
        "add parked build",
    );

    let workspace = ChatWorkspace::create(&repository, 49).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 49).unwrap();
    let inspector = broker.vm_gateway().gate_inspector.clone().unwrap();
    let readiness_budget = test_budget(TEST_LOADED_PROCESS_DEADLINE * 3);
    let ready_deadline = seeddesk_test_seal::hang_guard::deadline(readiness_budget);
    let mut stream = send_broker_request(
        &broker,
        BuildRequestKind::Acceptance,
        Some(readiness_budget),
    );
    read_until_stdout_marker(
        &mut stream,
        ready_deadline,
        b"parked-ready",
        "the parked fixture did not become ready",
    );

    let attempt = inspector
        .inspect(&crate::gate::GateInspectionRequest::default())
        .data["attempt_id"]
        .as_str()
        .expect("an adopted attempt must be inspectable")
        .to_owned();
    let (request, parking) = request_park_adoption(&inspector, &attempt, ready_deadline);
    inspector.adopt(&request).unwrap();
    request
        .reply
        .try_send(VmPortalReply::new(
            VmPortalOutcome::Ok,
            "parked",
            serde_json::json!({"attempt_id": attempt}),
        ))
        .unwrap();
    assert_eq!(parking.join().unwrap().outcome, VmPortalOutcome::Ok);

    fn latest_index(inspector: &GateInspector) -> Option<u64> {
        inspector
            .inspect(&crate::gate::GateInspectionRequest::PROCESSES)
            .data["output_tail"]
            .as_str()?
            .rsplit("parked-alive ")
            .find_map(|rest| rest.split_whitespace().next()?.parse().ok())
    }

    let lock_path = workspace.path.join("target/parked.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    // The build does a step of work for every tick the test hands it, and
    // the test keeps its end open until the build is cancelled, so the build
    // never runs out of work on its own.
    let mut ticks = OpenOptions::new()
        .write(true)
        .open(workspace.path.join("target/parked-ticks"))
        .unwrap();
    let deadline =
        seeddesk_test_seal::hang_guard::deadline(test_budget(TEST_LOADED_PROCESS_DEADLINE));
    let mut tick_and_await = |index: u64, what: &str| {
        ticks.write_all(b"tick\n").unwrap();
        super::await_gate_activity(
            deadline,
            || {
                assert!(
                    descendant_holds(&lock),
                    "the adopted sandbox descendant was torn down with its client"
                );
                latest_index(&inspector).is_some_and(|latest| latest >= index)
            },
            || what.to_owned(),
        );
    };
    tick_and_await(0, "the parked build reported no progress");
    drop(stream);

    for index in 1..=3 {
        tick_and_await(
            index,
            "the adopted build stopped advancing when its client disconnected",
        );
    }
    assert_eq!(
        inspector
            .inspect(&crate::gate::GateInspectionRequest::default())
            .data["broker_owns_wait"],
        true
    );

    // Exact-attempt cancellation still reaches an adopted gate, which is also
    // what proves the survival above was not simply a slow teardown.
    assert_eq!(
        inspector.cancel(&attempt).outcome,
        VmPortalOutcome::Ok,
        "cancelling an adopted attempt must still work"
    );
    assert_descendant_reaped_without_proof(
        &lock_path,
        &workspace,
        &broker,
        deadline,
        "the cancelled adopted sandbox descendant survived",
        "the cancelled build left its incomplete protected snapshot behind",
    );
}

/// The init of a contained command whose monitor was killed first reaches a
/// subreaper, so it is recognised by what it was — the init of a PID
/// namespace nested in the reader's — whatever its name.
#[test]
fn only_the_init_of_a_nested_pid_namespace_reads_as_an_adopted_sandbox_member() {
    let status =
        |nspid: &str| format!("Name:\tgit\nState:\tZ (zombie)\nNSpid:{nspid}\nVmPeak:\t0 kB\n");
    assert!(status_names_a_nested_namespace_init(&status("\t1496\t1")));
    assert!(status_names_a_nested_namespace_init(&status(
        "\t9\t1496\t1"
    )));
    // An ordinary process of the reader's own namespace, a process nested
    // below a namespace init rather than the init itself, and the reader's
    // own init.
    assert!(!status_names_a_nested_namespace_init(&status("\t1496")));
    assert!(!status_names_a_nested_namespace_init(&status("\t1496\t7")));
    assert!(!status_names_a_nested_namespace_init(&status("\t1")));
    assert!(!status_names_a_nested_namespace_init(
        "Name:\tgit\nState:\tZ (zombie)\n"
    ));
}

/// Pauses a supervised spawn in its pre-exec handshake to verify host reapers and other spawns
/// finish without blocking on the registry mutex, guarding against stalls during slow fork/exec on
/// loaded hosts.
#[test]
fn a_spawn_stalled_before_exec_does_not_stall_the_host_reapers_or_other_spawns() {
    use std::os::unix::process::CommandExt;

    let (mut release, checkpoint) = UnixStream::pair().unwrap();
    release
        .set_read_timeout(Some(test_budget(TEST_LOADED_PROCESS_DEADLINE)))
        .unwrap();
    let peer = release.as_raw_fd();
    let spawning = thread::spawn(move || {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exit 17"]);
        // SAFETY: only async-signal-safe syscalls on inherited descriptors.
        // Close the child's copy of the peer so a failed test also releases
        // the pause by dropping its endpoint instead of leaving a worker.
        unsafe {
            command.pre_exec(move || {
                libc::close(peer);
                let fd = checkpoint.as_raw_fd();
                let byte = b"r";
                if libc::write(fd, byte.as_ptr().cast(), 1) != 1 {
                    return Err(std::io::Error::last_os_error());
                }
                let mut byte = 0_u8;
                loop {
                    match libc::read(fd, (&mut byte as *mut u8).cast(), 1) {
                        1 => return Ok(()),
                        -1 if std::io::Error::last_os_error().kind()
                            == std::io::ErrorKind::Interrupted =>
                        {
                            continue
                        }
                        _ => return Err(std::io::Error::other("spawn checkpoint closed")),
                    }
                }
            });
        }
        let mut child = spawn_supervised_sandbox_child(&mut command).unwrap();
        wait_observed_child(&mut child).unwrap().code()
    });
    let mut ready = [0_u8];
    release.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"r");

    // A terminal sandbox member with no Child owner must be left alone
    // during the reservation, then consumed by the next ordinary host poll.
    // SAFETY: the fork fixture makes only async-signal-safe syscalls before
    // _exit; it is already inside this test's sealed PID namespace.
    let adopted = unsafe { libc::fork() };
    assert!(adopted >= 0);
    if adopted == 0 {
        unsafe {
            libc::prctl(libc::PR_SET_NAME, c"bwrap".as_ptr());
            libc::_exit(0);
        }
    }
    let exited = seeddesk_wait::Process::pin(u32::try_from(adopted).unwrap())
        .unwrap()
        .unwrap();
    let by = test_deadline(Duration::from_secs(2));
    assert!(exited
        .wait(&|| seeddesk_test_seal::hang_guard::remaining(by))
        .unwrap());

    let (completed, completion) = crate::events::mpsc::sync_channel(1);
    let polling = thread::spawn(move || {
        // These are the two reapers called by the chat host's main loop.
        assert_eq!(reap_adopted_sandbox_children_nonblocking(64), 0);
        let reaper = TerminatedChildReaper::default();
        // The host itself is not its child: ECHILD exercises the pending
        // reaper's registry removal without starting an unrelated process.
        reaper
            .pending
            .lock()
            .unwrap()
            .insert(unsafe { libc::getpid() }, Vec::new());
        assert!(reap_terminated_children_nonblocking(&reaper, 64));
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exit 19"]);
        let mut child = spawn_supervised_sandbox_child(&mut command).unwrap();
        let status = wait_observed_child(&mut child).unwrap();
        completed.send(status.code()).unwrap();
    });
    let before_release = completion.recv_timeout(test_budget(Duration::from_secs(2)));
    // Release and join even on failure: the old mutex-held spawn must fail
    // this assertion, without leaving its paused child or either worker.
    release.write_all(b"x").unwrap();
    assert_eq!(spawning.join().unwrap(), Some(17));
    polling.join().unwrap();
    assert_eq!(
        reap_adopted_sandbox_children_nonblocking(64),
        1,
        "the next host poll must reap the sandbox member it skipped"
    );
    assert_eq!(
        unsafe { libc::waitpid(adopted, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    assert_eq!(
        before_release.expect("host reapers or another spawn waited for unfinished fork/exec"),
        Some(19)
    );
}

#[test]
fn a_host_reaper_poll_leaves_contended_bookkeeping_for_the_worker() {
    let reaper = Arc::new(TerminatedChildReaper::default());
    let pid = unsafe { libc::getpid() };
    reaper.pending.lock().unwrap().insert(pid, Vec::new());
    for registry in [false, true] {
        let pending_guard = (!registry).then(|| reaper.pending.lock().unwrap());
        let registry_guard = registry.then(|| supervised_sandbox_children().lock().unwrap());
        let (completed, completion) = crate::events::mpsc::sync_channel(1);
        let reaper = Arc::clone(&reaper);
        let polling = thread::spawn(move || {
            let empty = reap_terminated_children_nonblocking(&reaper, 64);
            if registry {
                assert_eq!(reap_adopted_sandbox_children_nonblocking(64), 0);
            }
            completed.send(empty).unwrap();
        });
        let before_release = completion.recv_timeout(test_budget(Duration::from_secs(2)));
        drop(registry_guard);
        drop(pending_guard);
        polling.join().unwrap();
        assert!(
            !before_release.expect("host reaper poll waited for a bookkeeping mutex owner"),
            "a contended poll is not an empty queue"
        );
    }
    assert!(reap_terminated_children_nonblocking(&reaper, 64));
    assert!(reaper.pending.lock().unwrap().is_empty());
}

/// Verifies spawner fd-slot handoff and environment propagation: starts the sandbox with the
/// descriptor at the named slot, using a cleared environment when configured and the parent's
/// otherwise.
#[test]
fn a_sandbox_reads_what_it_is_handed_at_its_slot_in_its_builders_environment() {
    use seeddesk_core::spawner::{ChildValue, SlotRange};
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("bound");
    seeddesk_atomic_file::write(&path, b"bound\n").unwrap();
    let bound = File::open(&path).unwrap();
    let slot = SlotRange::BOUND_FILES.slot(0).unwrap();
    let run = |cleared: bool| {
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("read -r line <\"$1\"; printf '%s %s %s' \"$line\" \"${HOME:+home}\" \"$KEPT\"")
            .arg("sandbox-slot-probe")
            .arg(ChildValue::path(slot).render());
        if cleared {
            command.env_clear();
        }
        command.env("KEPT", "kept");
        let mut sandbox = SandboxCommand::from(command);
        sandbox.inherit(bound.as_raw_fd(), slot);
        if cleared {
            sandbox.environment_cleared();
        }
        let output = sandbox.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(run(false), "bound home kept");
    assert_eq!(run(true), "bound  kept");
}

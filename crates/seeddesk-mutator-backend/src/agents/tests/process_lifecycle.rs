use super::helpers::*;
use super::*;
use seeddesk_core::spawner::{ChildValue, Slot};
use std::os::fd::AsFd;

struct TestProvider(AgentProcess);
impl Drop for TestProvider {
    fn drop(&mut self) {
        // Assertions must clean up the fixture before its workspace and stores
        // go, including after startup handed off the provider lease.
        self.0.startup_complete = false;
    }
}

#[track_caller]
fn await_first_message(process: &AgentProcess) {
    assert!(matches!(
        process
            .events
            .recv_timeout(TEST_LOADED_PROCESS_DEADLINE)
            .unwrap(),
        AgentEvent::Message { .. }
    ));
}

#[track_caller]
fn run_silent_status(mut command: SandboxCommand) -> std::process::ExitStatus {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
}

#[test]
fn a_provider_exit_fence_waits_for_output_after_reaping_its_monitor() {
    let command = sh_command("printf '{\"ready\":true}\\n'; exec sleep infinity");
    let mut provider = TestProvider(AgentProcess::start(command, Backend::Claude).unwrap());
    let process = &mut provider.0;
    await_first_message(process);
    process.mark_startup_complete();
    // Pin a writer in this process. Cleanup deliberately spares this process,
    // so the pipe remains open deterministically after the monitor is reaped.
    let writer = fs::OpenOptions::new()
        .write(true)
        .open(format!("/proc/{}/fd/1", process.child.id()))
        .unwrap();
    process.begin_fenced_termination();
    let exit = seeddesk_wait::Process::of_child(&process.child).unwrap();
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(exit.wait(&bound).unwrap());
    assert!(
        !process.poll_fenced_termination().unwrap(),
        "reaping the monitor exposed replacement while its output still had a writer"
    );
    assert!(
        process.child.try_wait().unwrap().is_some(),
        "the exact monitor was not reaped"
    );
    assert!(
        !process.poll_fenced_termination().unwrap(),
        "a second poll forgot the output fence after monitor reaping"
    );
    // A fork after the first scan can give another process the writer. Later
    // polls must keep scanning even though the monitor was already reaped.
    struct Writer(std::process::Child);
    impl Drop for Writer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut writer = Writer(
        Command::new("/bin/sleep")
            .arg("infinity")
            .stdin(Stdio::null())
            .stdout(Stdio::from(writer))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let writer_exit = seeddesk_wait::Process::of_child(&writer.0).unwrap();
    await_provider_fence(process, deadline);
    assert!(
        writer_exit.wait(&bound).unwrap(),
        "cleanup left the late writer alive"
    );
    writer.0.wait().unwrap();
}

// Snapshot descriptor holders, including fork-inherited copies. The lock's
// published acquisition PID alone cannot identify its surviving lineage.
fn provider_lock_holders(path: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let Ok(lock) = fs::metadata(path) else {
        return "lock metadata unavailable".into();
    };
    let Ok(processes) = fs::read_dir("/proc") else {
        return "procfs unavailable".into();
    };
    let mut holders = Vec::new();
    for process in processes.flatten() {
        if process
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        let Ok(descriptors) = fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        for descriptor in descriptors.flatten() {
            if !fs::metadata(descriptor.path())
                .is_ok_and(|fd| fd.dev() == lock.dev() && fd.ino() == lock.ino())
            {
                continue;
            }
            let status = fs::read_to_string(process.path().join("status")).unwrap_or_default();
            let identity = status
                .lines()
                .filter(|line| {
                    ["Name:", "State:", "PPid:", "NSpid:"]
                        .iter()
                        .any(|prefix| line.starts_with(prefix))
                })
                .collect::<Vec<_>>()
                .join(" ");
            let info =
                fs::read_to_string(process.path().join("fdinfo").join(descriptor.file_name()))
                    .unwrap_or_default();
            holders.push(format!(
                "pid={} fd={} {identity} fdinfo={info:?}",
                process.file_name().to_string_lossy(),
                descriptor.file_name().to_string_lossy()
            ));
        }
    }
    format!("descriptor holders (procfs snapshot): {holders:?}")
}

fn await_provider_fence(process: &mut AgentProcess, deadline: std::time::Instant) {
    while !process.poll_fenced_termination().unwrap() {
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "provider cleanup never settled its exit fence"
        );
        let remaining = seeddesk_test_seal::hang_guard::remaining(deadline).unwrap_or_default();
        let _ = process
            .events
            .recv_timeout(remaining.min(Duration::from_millis(50)));
    }
}

fn claim_after_provider_cleanup(
    process: &mut AgentProcess,
    store: &crate::ChatStore,
    identity: &str,
    observe_exit_first: bool,
    deadline: std::time::Instant,
) -> crate::ChatProcessExclusion {
    loop {
        // A killed monitor may leave its namespace init alive. Keep driving
        // the same cleanup the host drives instead of blocking on its lease
        // while the only code that can kill its holder is stopped here.
        process.begin_fenced_termination();
        if !observe_exit_first || process.poll_fenced_termination().unwrap() {
            if let Some(exclusion) = store.probe_chat_process_exclusion(identity).unwrap() {
                return exclusion;
            }
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "provider exclusion was not released after sandbox termination: observe_exit_first={observe_exit_first} monitor={} {}; {}",
            process.child.id(),
            fs::read_to_string(format!("/proc/{}/status", process.child.id())).unwrap_or_default(),
            provider_lock_holders(&store.process_lock_path(identity))
        );
        // Output closure wakes this wait. Its bound also gives throttled
        // cleanup another poll if a holder appeared during the last scan.
        let remaining = seeddesk_test_seal::hang_guard::remaining(deadline).unwrap_or_default();
        let _ = process
            .events
            .recv_timeout(remaining.min(Duration::from_millis(50)));
    }
}

#[test]
fn a_stop_releases_the_lease_of_an_orphaned_namespace_init() {
    use std::io::BufRead;
    use std::os::unix::net::UnixStream;

    // Suppress Bubblewrap's parent-death hook to model a missed prearm race deterministically; init
    // still holds --sync-fd.
    for observe_exit_first in [true, false] {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 43).unwrap();
        let (_store_temporary, store) = test_chat_store();
        let lease = store
            .claim_chat_process_presence(&workspace.identity)
            .unwrap()
            .unwrap();
        let (info, report) = UnixStream::pair().unwrap();
        info.set_read_timeout(Some(TEST_LOADED_PROCESS_DEADLINE))
            .unwrap();
        let mut command =
            seeddesk_core::sandbox::background_namespace_command(Path::new("/usr/bin/bwrap"))
                .unwrap();
        command
            .args([
                "--ro-bind",
                "/",
                "/",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--unshare-pid",
                "--new-session",
            ])
            .arg("--sync-fd")
            .arg(ChildValue::number(Slot::BWRAP_SYNC).render())
            .arg("--info-fd")
            .arg(ChildValue::number(Slot::BWRAP_INFO).render())
            .args([
                "/bin/sh",
                "-c",
                "printf '{\"ready\":true}\\n'; exec sleep infinity",
            ]);
        let mut command = SandboxCommand::from(command);
        command
            .inherit(lease.file.as_raw_fd(), Slot::BWRAP_SYNC)
            .inherit(report.as_raw_fd(), Slot::BWRAP_INFO);
        struct Fixture {
            process: AgentProcess,
            init: Option<seeddesk_wait::Process>,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                if let Some(init) = &self.init {
                    unsafe {
                        libc::syscall(
                            libc::SYS_pidfd_send_signal,
                            init.as_fd().as_raw_fd(),
                            libc::SIGKILL,
                            std::ptr::null::<libc::siginfo_t>(),
                            0,
                        );
                    }
                }
                self.process.startup_complete = false;
            }
        }
        let mut fixture = Fixture {
            process: AgentProcess::start_with_provider_lease(command, Backend::Claude, lease)
                .unwrap(),
            init: None,
        };
        drop(report);
        let mut reader = std::io::BufReader::new(info);
        let mut text = String::new();
        loop {
            let mut line = String::new();
            assert!(
                reader.read_line(&mut line).unwrap() != 0,
                "bwrap info ended before the child identity"
            );
            text.push_str(&line);
            if line.trim() == "}" {
                break;
            }
        }
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let init = u32::try_from(value["child-pid"].as_u64().unwrap()).unwrap();
        fixture.init = Some(seeddesk_wait::Process::pin(init).unwrap().unwrap());
        await_first_message(&fixture.process);
        fixture.process.mark_startup_complete();
        fixture.process.begin_fenced_termination();
        let monitor = seeddesk_wait::Process::of_child(&fixture.process.child).unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
        assert!(monitor
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .unwrap());
        assert!(
            store
                .probe_chat_process_exclusion(&workspace.identity)
                .unwrap()
                .is_none(),
            "orphan init did not retain the lease"
        );
        let replacement = claim_after_provider_cleanup(
            &mut fixture.process,
            &store,
            &workspace.identity,
            observe_exit_first,
            deadline,
        );
        await_provider_fence(&mut fixture.process, deadline);
        assert!(fixture.process.poll_fenced_termination().unwrap());
        drop(replacement);
    }
}

#[test]
fn provider_exclusion_outlives_the_host_copy_until_the_real_sandbox_exits() {
    // Exercise both observation orders. Cleanup kills surviving writers;
    // lease release itself is independent of when the host reaps the monitor.
    for observe_exit_first in [true, false] {
        let (_temporary, repository) = test_repository();
        let workspace = ChatWorkspace::create(&repository, 43).unwrap();
        let broker = ChatBuildBroker::start(&workspace, 43).unwrap();
        let (_store_temporary, store) = test_chat_store();
        let lease = store
            .claim_chat_process_presence(&workspace.identity)
            .unwrap()
            .expect("first provider owns the exclusion lease");
        let ready = workspace.path.join("provider-sandbox.ready");
        let command = workspace
            .sandboxed_agent_command(
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    "printf 'ready\\n' > \"$1\"; exec sleep infinity".to_owned(), // atomic-write: exempt only its existence is tested
                    "sh".to_owned(),
                    ready.to_string_lossy().into_owned(),
                ],
                43,
                AgentModel::CodexSol,
                broker.access(),
                Some(lease.file.as_raw_fd()),
            )
            .unwrap();
        let mut provider = TestProvider(
            AgentProcess::start_with_provider_lease(command, Backend::Codex, lease).unwrap(),
        );
        let process = &mut provider.0;
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        let appeared = seeddesk_wait::Changes::of(&workspace.path).unwrap();
        let exit = seeddesk_wait::Process::of_child(&process.child).unwrap();
        while !ready.exists() {
            assert!(
                !exit.ended().unwrap(),
                "the real provider sandbox exited before reporting readiness"
            );
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "the provider sandbox never became ready"
            );
            seeddesk_wait::first_ready(
                &[
                    (appeared.as_fd(), seeddesk_wait::Interest::Readable),
                    (exit.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                &bound,
            )
            .unwrap();
            appeared.forget().unwrap();
        }
        // This fixture has now started successfully. Failed startups retain
        // their host lease until cleanup; this test observes the sandbox's lease.
        process.mark_startup_complete();
        assert!(
            !crate::child_exit_observed_without_reaping(&process.child).unwrap(),
            "the real provider sandbox must remain alive after descriptor handoff"
        );
        assert!(
            store
                .probe_chat_process_exclusion(&workspace.identity)
                .unwrap()
                .is_none(),
            "dropping the host-side File must not unlock a live provider sandbox"
        );

        process.begin_fenced_termination();
        let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
        let replacement = claim_after_provider_cleanup(
            process,
            &store,
            &workspace.identity,
            observe_exit_first,
            deadline,
        );
        // In this order, deliberately acquire the released lease before asking
        // the host to reap the monitor. Cleanup observes exit without reaping.
        await_provider_fence(process, deadline);
        assert!(
            process.poll_fenced_termination().unwrap(),
            "exit proof remains settled"
        );
        drop(replacement);
    }
}

#[test]
fn workspace_sandboxes_have_visible_sessions_inside_their_pid_namespace() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 47).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 47).unwrap();
    let check = "import os; pgid = os.getpgid(0); sid = os.getsid(0); assert pgid > 0 and sid > 0; assert os.path.isdir(f'/proc/{pgid}') and os.path.isdir(f'/proc/{sid}')";

    let agent_status = workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/python3"),
            &["-c".to_owned(), check.to_owned()],
            47,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap()
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        agent_status.status.success(),
        "agent sandbox session check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&agent_status.stdout),
        String::from_utf8_lossy(&agent_status.stderr)
    );

    let build_status = run_silent_status(
        workspace
            .sandboxed_build_helper_command(
                Path::new("/usr/bin/python3"),
                &["-c".to_owned(), check.to_owned()],
                47,
            )
            .unwrap(),
    );
    assert!(build_status.success());
}

#[test]
fn only_guest_booting_broker_commands_hold_kvm_and_shared_vm_state() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 61).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 61).unwrap();
    let lock = ensure_vm_acceptance_lock(&workspace.common_git_directory).unwrap();
    // Every sandbox shows the shared cache at canonical's own path; nothing
    // is mounted for it below the chat's worktree.
    let cache_marker = repository.join("tests/vm/cache/shared-marker");
    let canonical_cache_write = repository.join("tests/vm/cache/helper-write");
    let focused_cache_write = workspace
        .canonical_root
        .join("tests/vm/cache/focused-helper-write");
    let shown_cache = workspace.canonical_root.join("tests/vm/cache");
    let worktree_cache = workspace.path.join("tests/vm/cache");
    seeddesk_atomic_file::write(&cache_marker, "shared cache\n").unwrap();
    assert!(
        lock.is_file(),
        "the shared lock exists outside every sandbox"
    );
    let priority_check = "test \"${SEEDDESK_BACKGROUND_WORK_MINIMUM_NICE:-}\" = 10 && \
        test \"$(/usr/bin/nice)\" -ge 10";
    let check = format!(
        "{priority_check} && test ! -e /dev/kvm && test ! -e {} && test -e {}",
        lock.display(),
        broker.access().vm_socket_path.display()
    );
    let agent_status = workspace
        .sandboxed_agent_command(
            Path::new("/bin/sh"),
            &["-c".to_owned(), check],
            61,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )
        .unwrap()
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        agent_status.status.success(),
        "an ordinary agent sandbox must reach neither the KVM device nor the shared VM \
             slot lock, and must reach its own bounded VM portal: stdout={} stderr={}",
        String::from_utf8_lossy(&agent_status.stdout),
        String::from_utf8_lossy(&agent_status.stderr)
    );

    let diagnostic_status = run_silent_status(
        workspace
            .sandboxed_vm_build_helper_command(
                Path::new("/bin/sh"),
                &[
                    "-c".to_owned(),
                    format!(
                        "{priority_check} && test ! -e /dev/kvm && test ! -e \"$1\" && test -r \"$2\" && \
                         ! touch \"$3\" && test ! -e \"$4\" && test -z \
                         \"${{SEEDDESK_VALIDATION_VM_CACHE+x}}${{SEEDDESK_VALIDATION_VM_LOCK+x}}\""
                    ),
                    "seeddesk-vm-diagnostic-sandbox".to_owned(),
                    lock.to_string_lossy().into_owned(),
                    cache_marker.to_string_lossy().into_owned(),
                    canonical_cache_write.to_string_lossy().into_owned(),
                    worktree_cache.to_string_lossy().into_owned(),
                ],
                61,
            )
            .unwrap(),
    );
    assert!(
        diagnostic_status.success(),
        "a diagnostic bundle build may read the shared cache but must receive no VM \
             hardware, shared lock, writable cache, or acceptance environment"
    );
    assert!(!canonical_cache_write.exists());

    // The authoritative validation path keeps the lock and writable cache,
    // because those serialize and provision the acceptance guests that
    // `make check` boots.
    let vm_write_args = |tag: &str, target: &Path| {
        vec![
            "-c".to_owned(),
            format!(
                "{priority_check} && test -e \"$1\" && \
                 test -n \"${{SEEDDESK_VALIDATION_VM_CACHE+x}}\" && \
                 test -n \"${{SEEDDESK_VALIDATION_VM_LOCK+x}}\" && \
                 test \"$SEEDDESK_VALIDATION_VM_CACHE\" = \"$3\" && touch \"$2\""
            ),
            tag.to_owned(),
            lock.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
            shown_cache.to_string_lossy().into_owned(),
        ]
    };
    let build_status = run_silent_status(
        workspace
            .sandboxed_build_helper_command(
                Path::new("/bin/sh"),
                &vm_write_args("seeddesk-vm-acceptance-sandbox", &canonical_cache_write),
                61,
            )
            .unwrap(),
    );
    assert!(build_status.success());
    assert!(canonical_cache_write.is_file());

    let focused_status = run_silent_status(
        workspace
            .sandboxed_focused_vm_test_helper_command(
                Path::new("/bin/sh"),
                &vm_write_args("seeddesk-focused-vm-sandbox", &focused_cache_write),
                61,
            )
            .unwrap(),
    );
    assert!(focused_status.success());
    assert!(repository
        .join("tests/vm/cache/focused-helper-write")
        .is_file());
}

#[test]
fn an_agent_leads_its_own_process_group() {
    let mut process =
        AgentProcess::start(sh_command("exec sleep infinity"), Backend::Claude).unwrap();
    let agent = i32::try_from(process.child.id()).unwrap();
    assert_eq!(
        unsafe { libc::getpgid(agent) },
        agent,
        "an agent must lead its own group; signalling one that did not \
             would signal this window's own group"
    );
    assert_ne!(agent, unsafe { libc::getpgid(0) });

    process.terminate();
    assert!(wait_until_gone(agent));
    // Dropping a stopped agent must not signal its number a second time.
    drop(process);
}

/// Stops must kill only pipe writers, never read-end holders: fork-exec windows briefly inherit
/// host read ends, so killing readers would SIGKILL concurrent post-gate Git checks.
/// Uses a shell pipeline so this process holds neither end and parallel test forks cannot pollute
/// the scan.
#[test]
fn a_stop_kills_the_output_pipes_writer_and_spares_a_holder_of_its_read_end() {
    struct Pipeline(std::process::Child);
    impl Drop for Pipeline {
        fn drop(&mut self) {
            crate::kill_process_group(&self.0);
            let _ = self.0.wait();
        }
    }

    let pipeline = Pipeline(
        Command::new("/bin/sh")
            .args(["-c", "sleep infinity | sleep infinity"])
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let shell = pipeline.0.id().to_string();
    let holding = |descriptor: &str| -> Option<(i32, String)> {
        fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
            let stat = fs::read_to_string(entry.path().join("stat")).ok()?;
            let (_, after_command) = stat.rsplit_once(')')?;
            (after_command.split_whitespace().nth(1)? == shell
                && fs::read_to_string(entry.path().join("comm")).ok()?.trim() == "sleep")
                .then_some(())?;
            let target = fs::read_link(entry.path().join("fd").join(descriptor)).ok()?;
            let target = target.to_str()?.to_owned();
            target.starts_with("pipe:[").then_some(())?;
            Some((entry.file_name().to_str()?.parse().ok()?, target))
        })
    };
    let deadline = test_deadline(Duration::from_secs(10));
    let (writer, reader, pipe) = loop {
        if let (Some((writer, written)), Some((reader, read))) = (holding("1"), holding("0")) {
            if written == read {
                break (writer, reader, written);
            }
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "the pipeline never started"
        );
        // Another process starting announces nothing to this one; look again.
        thread::yield_now();
    };
    let inode = pipe
        .trim_start_matches("pipe:[")
        .trim_end_matches(']')
        .parse()
        .unwrap();

    assert!(kill_output_pipe_holders(&[inode]) >= 1);

    assert!(wait_until_gone(writer), "the pipe's writer survived");
    assert!(
        foreign_process_runs(reader),
        "a process holding only the read end was killed"
    );
    drop(pipeline);
}

#[test]
fn a_stop_ends_a_provider_whose_output_outlived_its_killed_leader() {
    // Models Bubblewrap's monitor being killed before `--die-with-parent` arms, leaving a
    // descendant holding stdout outside the killed group.
    // `setsid` moves it out of the group before announcing, so group kills cannot reach it.
    let command = sh_command(
        r#"setsid /bin/sh -c 'echo "{\"escaped\":$$}"; exec sleep infinity' & exec sleep infinity"#,
    );
    let mut process = AgentProcess::start(command, Backend::Claude).unwrap();
    let escaped = match process
        .events
        .recv_timeout(test_budget(Duration::from_secs(10)))
    {
        Ok(AgentEvent::Message { bytes, .. }) => {
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            i32::try_from(value["escaped"].as_i64().unwrap()).unwrap()
        }
        _ => panic!("the escaped holder never announced itself"),
    };
    assert_ne!(
        unsafe { libc::getpgid(escaped) },
        i32::try_from(process.child.id()).unwrap()
    );

    // Every stop poll begins the fenced termination again, as a chat's stop
    // does while it waits for the output to close.
    let deadline = test_deadline(Duration::from_secs(10));
    loop {
        process.begin_fenced_termination();
        match process.events.recv_timeout(Duration::from_millis(50)) {
            Ok(AgentEvent::Ended) => break,
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "the output of a provider whose leader was killed never closed"
        );
    }
    assert!(
        wait_until_gone(escaped),
        "the escaped holder survived the stop"
    );
    let deadline = test_deadline(Duration::from_secs(10));
    let leader = seeddesk_wait::Process::of_child(&process.child).ok();
    while !process.poll_fenced_termination().unwrap() {
        assert!(
            leader.as_ref().is_some_and(|leader| leader
                .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
                .unwrap()),
            "the killed leader was never reaped"
        );
    }
}

#[test]
fn incomplete_agent_startup_cannot_orphan_the_spawned_child() {
    let child = spawn_sh_group("exec sleep infinity");
    let pid = i32::try_from(child.id()).unwrap();
    assert!(foreign_process_runs(pid));
    drop(AgentStartupGuard::new(child));
    assert!(
        wait_until_gone(pid),
        "dropping armed startup supervision must kill and reap the child"
    );
}

#[test]
fn startup_guard_forgets_a_child_after_try_wait_reaps_it() {
    let child = spawn_sh_group("exit 0");
    let pid = i32::try_from(child.id()).unwrap();
    let exit = seeddesk_wait::Process::of_child(&child).unwrap();
    let mut guard = AgentStartupGuard::new(child);
    let deadline = test_deadline(Duration::from_secs(10));
    assert!(
        exit.wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .unwrap(),
        "short-lived child did not exit"
    );
    assert!(guard.try_wait().unwrap().is_some());
    assert!(guard.child.is_none());
    assert!(!foreign_process_runs(pid));
    // Drop must have no PID left to signal after `try_wait` reaped it.
    drop(guard);
}

#[test]
fn startup_failure_can_synchronously_reap_before_owner_cleanup() {
    let child = spawn_sh_group("exec sleep infinity");
    let pid = i32::try_from(child.id()).unwrap();
    let guard = AgentStartupGuard::new(child);

    guard.terminate_and_reap().unwrap();

    assert!(
        !foreign_process_runs(pid),
        "blocking startup cleanup must observe the child gone before ownership rollback"
    );
}

#[test]
fn every_failed_startup_exit_kills_an_escaped_output_writer() {
    for path in ["guard-drop", "guard-terminate", "process-drop"] {
        let mut command = sh_command(
            r#"setsid /bin/sh -c 'echo "{\"escaped\":$$}"; exec sleep infinity' & exec sleep infinity"#,
        );
        let escaped = if path == "process-drop" {
            let process = AgentProcess::start(command, Backend::Claude).unwrap();
            let event = process
                .events
                .recv_timeout(test_budget(TEST_LOADED_PROCESS_DEADLINE))
                .unwrap();
            let AgentEvent::Message { bytes, .. } = event else {
                panic!("escaped writer did not announce itself");
            };
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            let pid = value["escaped"].as_i64().unwrap() as i32;
            drop(process);
            pid
        } else {
            command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            let child = command.spawn().unwrap();
            let guard = AgentStartupGuard::new(child);
            // Borrow the same read end the guard retains. No descriptor copy.
            let mut output = BufReader::new(guard.stdout.clone().unwrap());
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            let pid = value["escaped"].as_i64().unwrap() as i32;
            drop(output);
            if path == "guard-terminate" {
                // SIGKILL may still be completing when the checked cleanup
                // reports its deferred fence; both exits must kill the holder.
                let _ = guard.terminate_and_reap();
            } else {
                drop(guard);
            }
            pid
        };
        assert!(
            wait_until_gone(escaped),
            "{path}: escaped writer survived failed startup"
        );
    }
}

#[test]
fn an_exited_provider_never_mirrors_its_replacements_sign_in_into_its_own_account() {
    // After an account switch, the replacement overwrites shared private provider state while the
    // outgoing provider is still retained.
    // The old provider must stop mirroring at its exit fence or it overwrites the old account's
    // profile with the new sign-in.
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 76).unwrap();
    let left = temporary.path().join("account-left");
    let taken = temporary.path().join("account-taken");
    let sign_in = |token: &str| format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}"}}}}"#);
    let (left_login, taken_login, left_renewed) = (
        sign_in("left-login"),
        sign_in("taken-login"),
        sign_in("left-renewed"),
    );
    for (profile, login) in [(&left, &left_login), (&taken, &taken_login)] {
        fs::create_dir(profile).unwrap();
        seeddesk_atomic_file::write(profile.join(".credentials.json"), login).unwrap();
    }
    let mut provider =
        TestProvider(AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap());
    let process = &mut provider.0;
    let state = ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &left).unwrap();
    // The provider renews its sign-in shortly before it is stopped.
    seeddesk_atomic_file::write(state.root.join(".credentials.json"), &left_renewed).unwrap();
    process.provider_state = Some(state);
    process.begin_fenced_termination();
    await_provider_fence(
        process,
        seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE),
    );
    assert!(
        process.provider_state.is_none(),
        "a provider proven gone still mirrors its account's sign-in"
    );
    assert_eq!(
        fs::read_to_string(left.join(".credentials.json")).unwrap(),
        left_renewed,
        "the sign-in the provider renewed before it exited was not kept"
    );

    let replacement = ProviderState::prepare(&workspace, AgentModel::ClaudeOpus, &taken).unwrap();
    drop(provider);
    drop(replacement);
    assert_eq!(
        fs::read_to_string(left.join(".credentials.json")).unwrap(),
        left_renewed,
        "the account the chat left now holds the sign-in of the account it moved to"
    );
    assert_eq!(
        fs::read_to_string(taken.join(".credentials.json")).unwrap(),
        taken_login
    );
}

#[test]
fn a_quarantine_providers_stderr_reaches_only_its_private_file() {
    let (_store_temporary, store) = test_chat_store();
    let identity = uuid::Uuid::new_v4().simple().to_string();
    let lease = store
        .claim_chat_process_presence(&identity)
        .unwrap()
        .expect("the stub owns the exclusion lease");
    let kept = store.quarantine_stderr_path(&identity);
    let marker = format!("quarantine-stderr-marker-{}", uuid::Uuid::new_v4().simple());
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "printf '%s\\n' \"$1\" >&2; printf '{\"ready\":true}\\n'; exec cat >/dev/null",
        "sh",
        &marker,
    ]);
    let mut command = SandboxCommand::from(command);
    command.quarantine_stderr(kept.clone());
    let mut provider = TestProvider(
        AgentProcess::start_with_provider_lease(command, Backend::Claude, lease).unwrap(),
    );
    let process = &mut provider.0;
    // The stub wrote its marker to standard error before this line.
    await_first_message(process);
    process.mark_startup_complete();
    // A fenced request is written only after the diagnostic reader has
    // handled every byte already in the pipe, the marker among them.
    process.input.begin_turn(1).unwrap();
    let delivery = process
        .input
        .send(b"{}\n".to_vec(), true)
        .unwrap()
        .expect("a tracked request has a delivery");
    loop {
        match process
            .events
            .recv_timeout(TEST_LOADED_PROCESS_DEADLINE)
            .unwrap()
        {
            AgentEvent::InputWritten { delivery_id } if delivery_id == delivery => break,
            AgentEvent::Failed(error) => panic!("the stub failed: {error}"),
            _ => {}
        }
    }
    let file = fs::read_to_string(&kept).unwrap();
    assert!(file.contains(&marker), "{file:?}");
    assert_eq!(
        fs::metadata(&kept).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let recorded = crate::diagnostics::recorded_diagnostics();
    assert!(
        recorded.iter().all(|line| !line.contains(&marker)),
        "the marker reached the component log"
    );
    assert!(recorded.iter().any(|line| {
        line.starts_with("mutator_quarantine_provider_stderr backend=")
            && line.contains("kept=true")
    }));
}

#[test]
fn a_quarantine_stderr_file_keeps_its_newest_bytes_within_its_limit() {
    let directory = tempfile::tempdir().unwrap();
    let kept = directory.path().join("chat.quarantine-stderr");
    let line = [b'a'; 4096];
    let limit = usize::try_from(MAX_QUARANTINE_STDERR_BYTES).unwrap();
    for _ in 0..(limit / line.len()) {
        append_quarantine_stderr(&kept, &line).unwrap();
    }
    assert_eq!(
        fs::metadata(&kept).unwrap().len(),
        MAX_QUARANTINE_STDERR_BYTES
    );
    append_quarantine_stderr(&kept, b"newest\n").unwrap();
    let length = fs::metadata(&kept).unwrap().len();
    assert!(length <= MAX_QUARANTINE_STDERR_BYTES, "{length}");
    assert!(fs::read(&kept).unwrap().ends_with(b"newest\n"));

    // A link planted at the file's name is refused, never followed.
    let outside = directory.path().join("outside");
    seeddesk_atomic_file::write(&outside, b"kept").unwrap();
    let linked = directory.path().join("linked.quarantine-stderr");
    std::os::unix::fs::symlink(&outside, &linked).unwrap();
    assert!(append_quarantine_stderr(&linked, b"stderr").is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"kept");
}

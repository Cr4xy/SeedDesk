//! What a headless session finds of the machine it runs on: nothing of the
//! person's live desktop, and nothing that could change what it does.
//!
//! The warning collector asks the package manager for upgrades, the Start
//! menu and window marks read the installed programs and icons, autostart
//! reads the host's entries and looks for what already runs, and the tray and
//! media hosts join whatever buses the account's runtime directory holds. On
//! a real session each is the point; in a headless one each would make a
//! scenario's bar, menus and timing depend on what this machine has
//! installed and runs, and would reach a live session running on it as the
//! same account. `seeddesk_test_seal` withholds all of it from the whole test
//! process, and these tests hold it to that from inside a sealed test, from
//! a program it starts, and from the generation a session starts.

use super::*;
use seeddesk_test_seal::proof::{host_reach_in_child, host_reach_in_process, HostWitness};
use std::process::Command;

/// Verifies the full seal isolation invariant: blocks host runtime dir/buses, abstract sockets,
/// loopback ports, network interfaces, programs/icons/autostart, package state,
/// journal/coredumpctl, systemd, home/tmp, processes, and devices.
#[test]
fn a_sealed_test_reaches_nothing_of_the_host() {
    seeddesk_test_seal::seal_test!(with HostWitness::open());
    assert_eq!(
        host_reach_in_process(),
        Vec::<String>::new(),
        "a sealed test can reach the host"
    );
}

#[test]
fn a_program_a_sealed_test_starts_reaches_nothing_of_the_host() {
    seeddesk_test_seal::seal_test!(with HostWitness::open());
    assert_eq!(
        host_reach_in_child(),
        Vec::<String>::new(),
        "a program a sealed test starts can reach the host"
    );
}

/// The generation a session starts shares the test's seal, and its
/// environment names no configuration directory of the host and no broker's
/// process-facts socket.
#[test]
fn a_headless_generation_runs_inside_the_tests_seal() {
    seeddesk_test_seal::seal_test!();
    let session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let generation = session.runtime.wayland.desktop.pid();
    for namespace in ["user", "mnt", "net", "pid", "ipc"] {
        let own =
            fs::read_link(format!("/proc/self/ns/{namespace}")).expect("the test's namespace");
        let its = fs::read_link(format!("/proc/{generation}/ns/{namespace}"))
            .expect("the generation's namespace");
        assert_eq!(
            its, own,
            "the generation left the test's {namespace} namespace"
        );
    }
    let environment = fs::read(format!("/proc/{generation}/environ")).expect("its environment");
    let environment = environment
        .split(|byte| *byte == 0)
        .map(String::from_utf8_lossy)
        .collect::<Vec<_>>();
    let config_dirs = environment
        .iter()
        .find_map(|variable| variable.strip_prefix("XDG_CONFIG_DIRS="))
        .expect("the generation is told its configuration search path");
    assert_eq!(
        fs::read_dir(Path::new(config_dirs))
            .expect("its configuration path")
            .count(),
        0,
        "the generation's configuration search path is not empty"
    );
    assert!(
        environment
            .iter()
            .any(|variable| variable == "SEEDDESK_GENERATION_CONTROL="),
        "the generation is told of a broker's process-facts socket: {environment:?}"
    );
}

/// Set for the one run of [`a_sealed_copy_that_waits_to_be_killed`] that
/// [`a_sealed_copy_dies_with_the_test_process_that_started_it`] starts.
const KILLED_ALONE: &str = "SEALED_COPY_KILLED_ALONE";

/// A sealed copy that starts a process of its own and then waits to be
/// killed. An ordinary run finds nothing to do here.
#[test]
fn a_sealed_copy_that_waits_to_be_killed() {
    if !seeddesk_test_seal::is_sealed() && std::env::var_os(KILLED_ALONE).is_none() {
        return;
    }
    seeddesk_test_seal::seal_test!();
    let mut sleeper = Command::new("/bin/sleep")
        .arg("infinity")
        .spawn()
        .expect("start a process inside the seal");
    println!("sealed and waiting");
    let _ = sleeper.wait();
    panic!("the process inside the seal ended before the test was killed");
}

/// A test process killed alone — as a time limit kills one, without its
/// process group — takes its sealed copy and everything the copy started
/// with it, rather than leaving them running on the machine.
#[test]
fn a_sealed_copy_dies_with_the_test_process_that_started_it() {
    seeddesk_test_seal::seal_test!();
    let mut test = Command::new(std::env::current_exe().expect("the test executable"))
        .args([
            "--exact",
            "compositor::headless::host::a_sealed_copy_that_waits_to_be_killed",
            "--nocapture",
        ])
        .env(KILLED_ALONE, "1")
        .env_remove(seeddesk_test_seal::SEALED_TEST_ENV)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start the test that is killed");
    let output = test.stdout.take().expect("its output");
    let (ready, waiting) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in io::BufRead::lines(io::BufReader::new(output)) {
            if line.is_ok_and(|line| line.contains("sealed and waiting")) {
                let _ = ready.send(());
            }
        }
    });
    waiting
        .recv_timeout(HANG_GUARD)
        .expect("the killed test's sealed copy started its process");
    let below = descendants(test.id());
    // Outside the seal the process that waits for it, inside it the
    // namespace's first process, the copy and the process the copy started.
    assert!(below.len() >= 4, "the killed test runs only {below:?}");

    // Each pinned while it is still the process listed, so a PID reused
    // after it ends is never waited for.
    let pinned = below
        .iter()
        .filter_map(|(pid, started)| {
            let process = seeddesk_wait::Process::pin(*pid).ok().flatten()?;
            (started_at(*pid) == Some(*started)).then_some(process)
        })
        .collect::<Vec<_>>();
    test.kill().expect("kill the test process alone");
    test.wait().expect("reap the killed test process");
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    for process in &pinned {
        let ended = process
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(guard))
            .unwrap();
        let left = below
            .iter()
            .filter(|(pid, started)| started_at(*pid) == Some(*started))
            .collect::<Vec<_>>();
        assert!(
            ended,
            "the killed test's sealed processes outlived it: {left:?}\n{}",
            crate::clock::harness::watchdog_report()
        );
    }
}

/// Every process below `pid`, each with the tick it started at, so a
/// process ID the kernel hands out again is not mistaken for it.
fn descendants(pid: u32) -> Vec<(u32, u64)> {
    let mut found = Vec::new();
    let mut frontier = vec![pid];
    while let Some(parent) = frontier.pop() {
        let Ok(tasks) = fs::read_dir(format!("/proc/{parent}/task")) else {
            continue;
        };
        for task in tasks.filter_map(Result::ok) {
            let children = fs::read_to_string(task.path().join("children")).unwrap_or_default();
            for child in children
                .split_whitespace()
                .filter_map(|child| child.parse().ok())
            {
                if let Some(started) = started_at(child) {
                    found.push((child, started));
                    frontier.push(child);
                }
            }
        }
    }
    found
}

/// When process `pid` started, or `None` once it is gone. A zombie is gone.
fn started_at(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = stat[stat.rfind(')')? + 2..]
        .split_whitespace()
        .collect::<Vec<_>>();
    if fields.first() == Some(&"Z") {
        return None;
    }
    fields.get(19)?.parse().ok()
}

#[test]
#[should_panic(expected = "runs only sealed off from the host")]
fn a_headless_session_refuses_to_start_in_an_unsealed_test() {
    let _ = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
}

#[test]
fn a_headless_bar_carries_no_warning_of_the_host() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    session.advance_in_steps(Duration::from_secs(2), Duration::from_millis(100));
    let inventory = session.ui_inventory();
    assert!(
        inventory
            .sources
            .iter()
            .flat_map(|source| source.nodes.iter())
            .any(|node| node.label == "Notifications"),
        "the bar's tray is not in the inventory at all"
    );
    assert_eq!(
        warnings_on_the_bar(&mut session),
        Vec::<String>::new(),
        "the headless bar carries warnings"
    );
    // Every backend's database is withheld, independently of os-release.
    // A fixture returns positive rows through the same cached policy the
    // collector uses; neither a missing sealed tool nor empty output can pass.
    use std::os::unix::fs::PermissionsExt;
    for backend in crate::host_profiles::Backend::all().iter().copied() {
        assert!(
            !backend.database().present_at(Path::new("/")),
            "the seal exposed a package database"
        );
        let tool = session.directory.path().join("fixture-package-query");
        let record = session
            .directory
            .path()
            .join("fixture-package-query-arguments");
        let cache = session.directory.path().join("fixture-cache");
        // Each native command the backend runs answers with its own rows: the
        // scan's upgrade rows, and installed versions where the scan names
        // only the upgrades.
        let rows = |program: &str| match backend {
            crate::host_profiles::Backend::Dpkg => {
                "fixture/noble 2.0 amd64 [upgradable from: 1.0]\n"
            }
            crate::host_profiles::Backend::Pacman => "fixture 1.0 -> 2.0 [ignored]\n",
            crate::host_profiles::Backend::Dnf if program == backend.query_tool() => {
                "fixture.x86_64\t1.0\n"
            }
            crate::host_profiles::Backend::Dnf => "Upgrades\nfixture.x86_64 2.0 updates\n",
        };
        seeddesk_atomic_file::write(&tool,
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" > \"$RECORD.new\"\n\
             mv \"$RECORD.new\" \"$RECORD\"\n\
             if [ \"$1\" = --nocolor ]; then printf index > \"$CHECKUPDATES_DB/sync/fixture.db.new\"; mv \"$CHECKUPDATES_DB/sync/fixture.db.new\" \"$CHECKUPDATES_DB/sync/fixture.db\"; exit 2; fi\n\
             if [ \"$1\" = -qq ]; then\n\
               for arg in \"$@\"; do\n\
                 case \"$arg\" in\n\
                   Dir::State::Lists=*) lists=${arg#Dir::State::Lists=}; printf index > \"$lists/fixture_Packages.new\"; mv \"$lists/fixture_Packages.new\" \"$lists/fixture_Packages\"; exit 0 ;;\n\
                 esac\n\
               done\n\
             fi\n\
             printf '%s' \"$ROWS\"\n\
             exit \"${STATUS:-0}\"\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let mut refreshes = 0;
        for refresh in [true, false] {
            let mut scanned = false;
            let upgrades = backend
                .scan_update_snapshot_cached_by(
                    &cache,
                    10_000,
                    refresh,
                    |program, arguments, database| {
                        if Some(program) == backend.update_scan().refresh_program {
                            assert!(refresh);
                            if backend == crate::host_profiles::Backend::Dpkg {
                                assert_eq!(arguments.first().copied(), Some("-qq"));
                                assert_eq!(arguments.last().copied(), Some("update"));
                                let config = arguments
                                    .windows(2)
                                    .find_map(|pair| (pair[0] == "-c").then_some(pair[1]))
                                    .expect("private apt config argument");
                                assert!(Path::new(config).starts_with(&cache), "{config}");
                                assert!(Path::new(config).is_file(), "{config}");
                                let lists = arguments
                                    .iter()
                                    .find_map(|arg| arg.strip_prefix("Dir::State::Lists="))
                                    .expect("private apt lists option");
                                assert!(Path::new(lists).starts_with(&cache), "{lists}");
                            }
                            refreshes += 1;
                        } else if program == backend.update_scan().program {
                            scanned = true;
                            let private = match backend {
                                crate::host_profiles::Backend::Pacman => {
                                    let database =
                                        database.expect("query the cached private database");
                                    assert!(database.join("sync/fixture.db").is_file());
                                    assert!(arguments
                                        .ends_with(&["--dbpath", database.to_str().unwrap()]));
                                    0
                                }
                                crate::host_profiles::Backend::Dpkg => {
                                    assert_eq!(arguments.first().copied(), Some("-o"));
                                    let lists = arguments
                                        .get(1)
                                        .and_then(|arg| arg.strip_prefix("Dir::State::Lists="))
                                        .expect("private apt lists option");
                                    let lists = Path::new(lists);
                                    assert!(lists.starts_with(&cache), "{lists:?}");
                                    assert!(lists.join("fixture_Packages").is_file());
                                    assert_eq!(
                                        arguments.get(2..6),
                                        Some(
                                            &[
                                                "-o",
                                                "Dir::Cache::pkgcache=",
                                                "-o",
                                                "Dir::Cache::srcpkgcache=",
                                            ][..]
                                        )
                                    );
                                    6
                                }
                                crate::host_profiles::Backend::Dnf => {
                                    // dnf reads SeedDesk's own cache and log options
                                    // before its command; nothing else precedes it.
                                    for (argument, option) in arguments
                                        .iter()
                                        .zip(["--setopt=cachedir=", "--setopt=logdir="])
                                    {
                                        let directory = argument.strip_prefix(option).unwrap();
                                        assert!(
                                            Path::new(directory).starts_with(&cache),
                                            "{argument}"
                                        );
                                    }
                                    2
                                }
                            };
                            assert!(arguments
                                .iter()
                                .skip(private)
                                .take(backend.update_scan().arguments.len())
                                .eq(backend.update_scan().arguments.iter()));
                        } else {
                            assert_eq!(program, backend.query_tool());
                        }
                        let mut command = Command::new(&tool);
                        command
                            .args(arguments)
                            .env_clear()
                            .env("PATH", "/usr/bin:/bin")
                            .env("RECORD", &record)
                            .env("ROWS", rows(program));
                        // dnf reports existing upgrades with status 100.
                        if backend == crate::host_profiles::Backend::Dnf
                            && program == backend.update_scan().program
                        {
                            command.env("STATUS", "100");
                        }
                        if let Some(database) = database {
                            command.env("CHECKUPDATES_DB", database);
                        }
                        let output = command.output().expect("ask the fixture package manager");
                        let recorded = fs::read_to_string(&record).unwrap();
                        let expected: String = arguments
                            .iter()
                            .map(|argument| format!("{argument}\n"))
                            .collect();
                        assert_eq!(recorded, expected);
                        Ok((
                            output.status.code(),
                            String::from_utf8(output.stdout)?,
                            String::from_utf8(output.stderr)?,
                        ))
                    },
                )
                .unwrap();
            assert!(scanned, "the backend's own scan program was not asked");
            assert_eq!(
                upgrades.len(),
                1,
                "the fixture must return an actual update"
            );
            assert_eq!(upgrades[0].package, "fixture");
            assert_eq!(upgrades[0].installed, "1.0");
            assert_eq!(upgrades[0].available, "2.0");
            assert!(upgrades.resolves_absence);
        }
        assert_eq!(
            refreshes,
            usize::from(backend.update_scan().refresh_program.is_some())
        );
    }
}

#[test]
fn missing_nvme_protection_is_visible_and_repair_clears_the_warning() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let root = session.directory.path().join("host-kernel");
    let device = root.join("sys/block/nvme0n1");
    fs::create_dir_all(device.join("mq/0")).unwrap();
    seeddesk_atomic_file::write(device.join("dev"), b"259:0\n").unwrap();
    session.wait_for("the NVMe protection warning badge", |session| {
        session.advance_a_frame();
        warnings_on_the_bar(session) == ["Warnings (1)"]
    });
    let inventory = session.ui_inventory();
    let badge = inventory
        .sources
        .iter()
        .flat_map(|source| &source.nodes)
        .find(|node| node.label == "Warnings (1)")
        .expect("the visible warnings badge");
    session.click(centre(badge));
    let inventory = session.ui_inventory();
    assert!(inventory
        .sources
        .iter()
        .flat_map(|source| &source.nodes)
        .any(|node| node
            .label
            .starts_with("Background jobs can delay disk access")));
    session.tap(keys::ESCAPE);

    let settings: serde_json::Value =
        serde_json::from_str(include_str!("../../../config/host-kernel-settings.json")).unwrap();
    let qos = root.join("sys/fs/cgroup/io.cost.qos");
    fs::create_dir_all(qos.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(
        &qos,
        format!("259:0 {}\n", settings["io_cost_qos"].as_str().unwrap()).as_bytes(),
    )
    .unwrap();
    session.wait_for("the repaired NVMe warning to clear", |session| {
        session.advance_a_frame();
        warnings_on_the_bar(session).is_empty()
    });
}

/// Missing fixed-service setup is visible and repair clears the notice in the
/// same running session. The host fixture keeps package state deterministic.
#[test]
fn missing_privileged_service_is_visible_and_repair_clears_the_warning() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let ready = session.directory.path().join("privileged-service-ready");
    seeddesk_atomic_file::write(&ready, b"0\n").unwrap();
    session.wait_for("the fixed-service setup warning badge", |session| {
        session.advance_a_frame();
        warnings_on_the_bar(session) == ["Warnings (1)"]
    });
    let inventory = session.ui_inventory();
    let badge = inventory
        .sources
        .iter()
        .flat_map(|source| &source.nodes)
        .find(|node| node.label == "Warnings (1)")
        .expect("the visible warnings badge");
    session.click(centre(badge));
    let inventory = session.ui_inventory();
    assert!(inventory
        .sources
        .iter()
        .flat_map(|source| &source.nodes)
        .any(|node| node.label.starts_with(
            "Background protection, process priority and disk accounting need host setup"
        )));
    session.tap(keys::ESCAPE);
    seeddesk_atomic_file::write(&ready, b"1\n").unwrap();
    session.wait_for("the repaired fixed-service warning to clear", |session| {
        session.advance_a_frame();
        warnings_on_the_bar(session).is_empty()
    });
}

pub(super) fn warnings_on_the_bar(session: &mut HeadlessSession) -> Vec<String> {
    session
        .ui_inventory()
        .sources
        .iter()
        .flat_map(|source| source.nodes.iter())
        .filter(|node| node.label.starts_with("Warnings"))
        .map(|node| node.label.clone())
        .collect()
}

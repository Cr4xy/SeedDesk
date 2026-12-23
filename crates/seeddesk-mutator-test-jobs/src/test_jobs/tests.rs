use super::test_support::*;
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[test]
fn the_declared_jobs_are_read_from_the_definitions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let definitions = read_definitions(&root.join("TestJobDefinitions.json")).unwrap();
    assert!(definitions
        .iter()
        .any(|definition| definition.id == "build-rust-mutator" && definition.kind == "build"));
    assert!(
        definitions
            .iter()
            .any(|definition| definition.id == "tests-mutator-frontend"
                && definition.depends_on == ["build-sdscheduler", "build-rust-mutator"]),
        "a job names the jobs it waits for"
    );
    assert!(
        definitions
            .iter()
            .any(|definition| definition.id == "build-app-gpu-canary" && definition.kind == "build"),
        "an app's own definitions are listed beside SeedDesk's"
    );
    let temporary = tempfile::tempdir().unwrap();
    let snapshot = read(temporary.path(), temporary.path(), &[]);
    assert!(snapshot.definitions.is_empty());
    assert!(snapshot
        .definitions_error
        .as_deref()
        .is_some_and(|error| error.contains("TestJobDefinitions.json")));
}

/// A named asset repository's apps follow SeedDesk's own, and one that takes a
/// built-in app's identifier takes its place, as the gate composes them.
#[test]
fn the_declared_jobs_of_named_repositories_follow_seeddesks_own() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let repository = tempfile::tempdir().unwrap();
    let standard = std::fs::read(root.join("apps/stopwatch/TestJobDefinitions.json")).unwrap();
    for app in ["stopwatch", "focus-timer"] {
        std::fs::create_dir_all(repository.path().join(app)).unwrap();
        seeddesk_atomic_file::write(repository.path().join(app).join("seeddesk-app.toml"), "")
            .unwrap();
        seeddesk_atomic_file::write(
            repository.path().join(app).join("TestJobDefinitions.json"),
            &standard,
        )
        .unwrap();
    }
    let repositories = [AssetRepositoryCheckout {
        name: "our-apps".to_owned(),
        checkout: repository.path().to_owned(),
    }];
    let definitions =
        read_definitions_with(&root.join("TestJobDefinitions.json"), &repositories).unwrap();
    let position = |id: &str| {
        let found: Vec<usize> = definitions
            .iter()
            .enumerate()
            .filter(|(_, definition)| definition.id == id)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(found.len(), 1, "{id} is declared once");
        found[0]
    };
    assert!(position("check-app-focus-timer") > position("check-app-notepad"));
    assert!(
        position("check-app-stopwatch") > position("check-app-notepad"),
        "the repository's stopwatch takes the built-in one's place, after SeedDesk's own"
    );
    assert_eq!(
        read_definitions_with(&root.join("TestJobDefinitions.json"), &[]).unwrap(),
        read_definitions(&root.join("TestJobDefinitions.json")).unwrap()
    );
}

#[test]
fn sdscheduler_health_reports_stopped_server_down_and_login_required() {
    let shared = tempfile::tempdir().unwrap();
    assert!(read_health(shared.path(), 1000.0).is_empty());

    sdscheduler_ipc::record_service_stopped(shared.path()).unwrap();
    assert_eq!(read_health(shared.path(), 1000.0), ["jobs.health.stopped"]);

    {
        let _server = serve_sdscheduler_status(
            shared.path(),
            json!({
                "done": true,
                "protocol_version": 1,
                "slots": 4,
                "draining": false,
                "active": [],
                "waiting": [],
                "queues": {},
                "runs": [],
                "machines": [
                    {"runner": "local", "running": 0, "state": "online"},
                    {"runner": "builder", "running": 0, "state": "online"}
                ]
            }),
        );
        assert!(read_health(shared.path(), 1000.0).is_empty());
    }

    {
        let _server = serve_sdscheduler_status(
            shared.path(),
            json!({
                "done": true,
                "protocol_version": 1,
                "slots": 4,
                "draining": false,
                "active": [],
                "waiting": [],
                "queues": {},
                "runs": [],
                "machines": [
                    {"runner": "local", "running": 0, "state": "online"},
                    {"runner": "builder", "running": 0, "state": "offline", "login_url": "https://login.example/abc"}
                ]
            }),
        );
        assert_eq!(
            read_health(shared.path(), 1000.0),
            ["jobs.health.server_login"]
        );
    }

    {
        let _server = serve_sdscheduler_status(
            shared.path(),
            json!({
                "done": true,
                "protocol_version": 1,
                "slots": 4,
                "draining": false,
                "active": [],
                "waiting": [],
                "queues": {},
                "runs": [],
                "machines": [
                    {"runner": "local", "running": 0, "state": "online"},
                    {"runner": "builder", "running": 0, "state": "offline", "reason": "ssh failed"}
                ]
            }),
        );
        assert_eq!(read_health(shared.path(), 1000.0), ["jobs.health.server"]);
    }

    // A successful status read cleared the stale service-stopped.json file,
    // so once the server stops again without any enabled remote servers or new
    // stopped note, health stays quiet.
    assert!(
        !sdscheduler_ipc::service_is_noted_stopped(shared.path()),
        "healthy status clears stale service-stopped note"
    );
    assert!(read_health(shared.path(), 1000.0).is_empty());
}

#[test]
fn sdscheduler_fleet_local_only_jobs_never_report_no_machine_and_maps_reserved_memory() {
    use seeddesk_workflow::sdscheduler_ipc::{
        ActiveRequestStatus, MachineStatus, OverallStatus, QueuedJobWaitMachine,
        QueuedJobWaitReason,
    };
    let status = OverallStatus {
        protocol_version: 1,
        machines: vec![
            MachineStatus {
                runner: "local".to_owned(),
                state: "online".to_owned(),
                ..Default::default()
            },
            MachineStatus {
                runner: "builder".to_owned(),
                state: "online".to_owned(),
                ..Default::default()
            },
        ],
        active: vec![ActiveRequestStatus {
            id: 42,
            worktree: "/tmp/wt".to_owned(),
            home: "builder".to_owned(),
            priority: vec![0, 0, -1],
            queue: "main".to_owned(),
            queued_jobs: vec![
                "local-only-job".to_owned(),
                "shared-job".to_owned(),
                "truly-impossible".to_owned(),
            ],
            wait_reasons: BTreeMap::from([
                (
                    "local-only-job".to_owned(),
                    QueuedJobWaitReason {
                        // Even if an older daemon puts home's "capability" as top-level code,
                        // local is eligible ("not_examined"), so this is NOT Waits::NoMachine.
                        code: "capability".to_owned(),
                        machines: vec![
                            QueuedJobWaitMachine {
                                runner: "builder".to_owned(),
                                code: "capability".to_owned(),
                                ..Default::default()
                            },
                            QueuedJobWaitMachine {
                                runner: "local".to_owned(),
                                code: "not_examined".to_owned(),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                ),
                (
                    "shared-job".to_owned(),
                    QueuedJobWaitReason {
                        code: "cpu_and_memory_reserved".to_owned(),
                        machines: vec![
                            QueuedJobWaitMachine {
                                runner: "builder".to_owned(),
                                code: "cpu_and_memory_reserved".to_owned(),
                                ..Default::default()
                            },
                            QueuedJobWaitMachine {
                                runner: "local".to_owned(),
                                code: "cpu".to_owned(),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                ),
                (
                    "truly-impossible".to_owned(),
                    QueuedJobWaitReason {
                        code: "capacity_memory".to_owned(),
                        machines: vec![
                            QueuedJobWaitMachine {
                                runner: "builder".to_owned(),
                                code: "capacity_memory".to_owned(),
                                ..Default::default()
                            },
                            QueuedJobWaitMachine {
                                runner: "local".to_owned(),
                                code: "capacity_memory".to_owned(),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                ),
            ]),
            ..Default::default()
        }],
        ..Default::default()
    };
    let fleet =
        fleet::from_sdscheduler_status(&status, 1000.0, &[], &BTreeMap::new(), &BTreeMap::new());
    let owner = &fleet.owners[0];
    assert_eq!(owner.waiting[0].name, "local-only-job");
    assert!(
        owner.waiting[0].waits.ready(),
        "local-only job with eligible local runner must be ready, got {:?}",
        owner.waiting[0].waits
    );
    assert_eq!(owner.waiting[0].machines, vec!["local"]);
    assert_eq!(owner.waiting[1].name, "shared-job");
    assert!(owner.waiting[1].waits.ready());
    assert_eq!(owner.waiting[2].name, "truly-impossible");
    assert_eq!(owner.waiting[2].waits, fleet::Waits::NoMachine);
    assert!(
        owner.refusals.contains(&(
            "builder".to_owned(),
            "resource_fit".to_owned(),
            Some("memory_reserved".to_owned())
        )),
        "{:?}",
        owner.refusals
    );
    assert!(
        !owner
            .refusals
            .iter()
            .any(|(venue, cause, _)| venue == "builder" && cause == "capability"),
        "local-only job must not pollute builder's refusals: {:?}",
        owner.refusals
    );
}

#[test]
fn sdscheduler_csv_history_fills_job_and_machine_measurements() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();

    let missing = read(shared, shared, &[]);
    assert_eq!(
        missing.measurements_gap,
        Some(MeasurementsGap::NotPublished)
    );
    assert!(missing.measurements.is_empty());

    let mut failed_build = new_run_row("f1", "build", "local", 1_790_000_050_000, 999.0);
    failed_build["outcome"] = json!("failed");
    publish_run_index(
        shared,
        "store",
        &[
            new_run_row("r1", "build", "local", 1_790_000_000_000, 400.0),
            new_run_row("r2", "build", "builder", 1_790_000_100_000, 300.0),
            failed_build,
            new_run_row("r3", "tests", "local", 1_790_000_200_000, 90.0),
        ],
        &[],
        Value::Null,
    );

    let snapshot = read(shared, shared, &[]);
    assert_eq!(snapshot.measurements_gap, None);
    let build = &snapshot.measurements["build"];
    assert_eq!(
        build.runs,
        Some(2),
        "failed runs are excluded from passing averages"
    );
    assert_eq!(build.average_seconds(), Some(350.0));
    assert_eq!(build.largest_seconds(), Some(400.0));
    assert_eq!(build.seconds, Some(300.0), "latest passing run");
    assert_eq!(build.at, Some(1_790_000_100));
    assert_eq!(
        snapshot.venue_measurements["local"]["build"].average_seconds(),
        Some(400.0)
    );
    assert_eq!(
        snapshot.venue_measurements["builder"]["build"].average_seconds(),
        Some(300.0)
    );
    assert_eq!(snapshot.measurements["tests"].runs, Some(1));
}

#[test]
fn sdscheduler_live_status_populates_fleet_and_scheduler_observation() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let chat_id = "0123456789abcdef0123456789abcdef";
    publish_run_index(
        shared,
        "store",
        &[
            new_run_row("r1", "tests-priority-a", "local", 1_790_000_000_000, 120.0),
            new_run_row("r2", "build-manager", "local", 1_790_000_000_000, 640.0),
        ],
        &[],
        Value::Null,
    );
    let _server = serve_sdscheduler_status(
        shared,
        json!({
            "done": true,
            "protocol_version": 1,
            "slots": 4,
            "draining": false,
            "active": [
                {
                    "id": 1,
                    "worktree": format!("/tmp/worktrees/{chat_id}/checkout"),
                    "chat_id": chat_id,
                    "base": "abc",
                    "commit": "def",
                    "seconds": 25.0,
                    "extra_builds": 0,
                    "jobs": {"running": 1, "waiting": 2},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, 100, -1],
                    "queue": "main"
                }
            ],
            "waiting": [
                {
                    "id": 2,
                    "worktree": "/tmp/merge-manager",
                    "jobs": 3,
                    "seconds": 10.0,
                    "priority": [0, 50],
                    "request_kind": "merge_manager",
                    "queue": "main"
                }
            ],
            "queues": {
                "main": {"active": 1, "waiting": 1, "cpu": 4.0}
            },
            "runs": [
                {
                    "request": 1,
                    "job": "tests-priority-a",
                    "run": "run-1",
                    "runner": "local",
                    "extra": false,
                    "on_luck": false,
                    "seconds": 15.0,
                    "remaining": 105.0,
                    "cpu": 3.5,
                    "ram": 2147483648_u64,
                    "swap": 0
                }
            ],
            "machines": [
                {
                    "runner": "local",
                    "running": 1,
                    "state": "online",
                    "free": {"cpu": 22.5, "cpuCount": 32, "ram": 64000000000_u64, "swap": 0, "disks": {}}
                },
                {
                    "runner": "builder",
                    "running": 0,
                    "state": "online",
                    "vm_jobs": true,
                    "free": {"cpu": 16.0, "cpuCount": 16, "ram": 32000000000_u64, "swap": 0, "disks": {}}
                }
            ]
        }),
    );

    let snapshot = read(shared, shared, &[]);
    assert_eq!(snapshot.scheduler_status.as_deref(), Some("active"));
    let status = snapshot.scheduler.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(status.machines.len(), 2);
    assert_eq!(status.runs.len(), 1);
    let fleet = snapshot.fleet.as_ref().unwrap();
    assert_eq!(fleet.owners.len(), 2);
    assert_eq!(
        fleet.owners[0].kind,
        fleet::OwnerKind::Chat(chat_id.to_owned())
    );
    assert_eq!(fleet.owners[0].waiting.len(), 2);
    assert_eq!(fleet.owners[1].kind, fleet::OwnerKind::MergeManager);
    assert_eq!(fleet.runs.len(), 1);
    assert_eq!(fleet.runs[0].name, "tests-priority-a");
    assert_eq!(fleet.runs[0].typical, Some(120.0));
    assert_eq!(fleet.runs[0].cpus, Some(3.5));
    assert_eq!(fleet.machines.len(), 2);
    assert_eq!(fleet.machines[0].venue, "local");
    assert_eq!(fleet.machines[0].cpus, Some(32.0));
    assert_eq!(fleet.machines[0].cpus_busy, Some(9.5));
}

#[test]
fn sdscheduler_fleet_attributes_chats_by_chat_id_and_app_rebuilds() {
    let chat_12 = "00000000000000000000000000000012";
    let chat_14 = "00000000000000000000000000000014";

    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let _server = serve_sdscheduler_status(
        shared,
        json!({
            "done": true,
            "protocol_version": 1,
            "slots": 3,
            "draining": false,
            "active": [
                {
                    "id": 107,
                    "worktree": format!("/media/user/disk/mutators/.seeddesk-mutator-worktrees/SeedDesk/chat-12-{chat_12}/SeedDesk"),
                    "chat_id": chat_12,
                    "base": "aaa",
                    "commit": "bbb",
                    "seconds": 30.0,
                    "extra_builds": 0,
                    "jobs": {"running": 1, "waiting": 1},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, 0, -29],
                    "queue": "main"
                },
                {
                    "id": 108,
                    "worktree": format!("/srv/data/mutators/.seeddesk-mutator-worktrees/SeedDesk/chat-14-{chat_14}.gate"),
                    "chat_id": chat_14,
                    "base": "aaa",
                    "commit": "ccc",
                    "seconds": 10.0,
                    "extra_builds": 0,
                    "jobs": {"running": 1, "waiting": 0},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, 100, -25],
                    "queue": "main"
                },
                {
                    "id": 28,
                    "worktree": "/home/user/projects/SeedDesk/.git/seeddesk/app-repository-builds/worktree",
                    "base": "aaa",
                    "commit": "422757c772",
                    "seconds": 5.0,
                    "extra_builds": 0,
                    "jobs": {"running": 1, "waiting": 0},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, -50],
                    "request_kind": "app_build",
                    "attempt_id": "asset-build:vaultapps:notes-vault",
                    "queue": "main"
                }
            ],
            "waiting": [
                {
                    "id": 122,
                    "worktree": format!("/media/user/disk/mutators/.seeddesk-mutator-worktrees/SeedDesk/chat-12-{chat_12}/SeedDesk"),
                    "chat_id": chat_12,
                    "jobs": 3,
                    "seconds": 20.0,
                    "priority": [0, 0, -29],
                    "queue": "main"
                }
            ],
            "queues": {
                "main": {"active": 2, "waiting": 1, "cpu": 4.0}
            },
            "runs": [
                {
                    "request": 107,
                    "job": "tests-core#run-1",
                    "base_job": "tests-core",
                    "run": "run-107",
                    "runner": "local",
                    "extra": false,
                    "on_luck": false,
                    "seconds": 12.0
                },
                {
                    "request": 108,
                    "job": "tests-app-reading-list",
                    "run": "run-108",
                    "runner": "local",
                    "extra": false,
                    "on_luck": false,
                    "seconds": 4.0
                },
                {
                    "request": 28,
                    "job": "build-app-notes-vault",
                    "run": "run-28",
                    "runner": "local",
                    "extra": false,
                    "on_luck": false,
                    "seconds": 3.0
                }
            ],
            "machines": []
        }),
    );

    let snapshot = read(shared, shared, &[]);
    let fleet = snapshot.fleet.as_ref().unwrap();
    // Chat 12's active (107) and waiting (122) requests merge under one Chat owner.
    assert_eq!(fleet.owners.len(), 3);
    assert_eq!(
        fleet.owners[0].kind,
        fleet::OwnerKind::Chat(chat_12.to_owned())
    );
    assert_eq!(fleet.owners[0].running, 1);
    assert_eq!(fleet.owners[0].waiting.len(), 4);
    assert_eq!(
        fleet.owners[1].kind,
        fleet::OwnerKind::Chat(chat_14.to_owned())
    );
    assert_eq!(fleet.owners[2].kind, fleet::OwnerKind::AppBuild);
    assert_eq!(fleet.owners[2].repositories, vec!["vaultapps"]);
}

#[test]
fn sdscheduler_fleet_ignores_folder_and_priority_guesses_and_maps_unconfirmed_to_other() {
    let chat_12 = "00000000000000000000000000000012";
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let folder_worktree = format!("/tmp/worktrees/chat-12-{chat_12}/SeedDesk");
    let unconfirmed_worktree = format!("/tmp/worktrees/chat-12-{chat_12}/unconfirmed");
    let _server = serve_sdscheduler_status(
        shared,
        json!({
            "done": true,
            "protocol_version": 1,
            "slots": 3,
            "draining": false,
            "active": [
                {
                    "id": 201,
                    "worktree": folder_worktree,
                    "base": "aaa",
                    "commit": "bbb",
                    "seconds": 10.0,
                    "extra_builds": 0,
                    "jobs": {"running": 1},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, 50],
                    "queue": "main"
                },
                {
                    "id": 202,
                    "worktree": unconfirmed_worktree,
                    "base": "aaa",
                    "commit": "ccc",
                    "seconds": 5.0,
                    "extra_builds": 0,
                    "jobs": {"running": 1},
                    "cancelling": false,
                    "home": "local",
                    "priority": [0, 0],
                    "request_kind": "unconfirmed",
                    "queue": "main"
                }
            ],
            "waiting": [],
            "queues": {},
            "runs": [],
            "machines": []
        }),
    );
    let snapshot = read(shared, shared, &[]);
    let fleet = snapshot.fleet.as_ref().unwrap();
    assert_eq!(fleet.owners.len(), 2);
    assert_eq!(fleet.owners[0].kind, fleet::OwnerKind::TerminalGate);
    assert_eq!(fleet.owners[1].kind, fleet::OwnerKind::Other);
    assert_eq!(
        fleet.owners[1].requester,
        format!("unconfirmed:{unconfirmed_worktree}")
    );
    assert_eq!(
        fleet::OwnerKind::of(Some(&fleet.owners[1].requester)),
        fleet::OwnerKind::Other
    );
}

#[test]
fn the_declared_jobs_are_read_again_only_when_they_changed() {
    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path().join("shared");
    let canonical = temporary.path().join("canonical");
    std::fs::create_dir_all(canonical.join("apps/notepad")).unwrap();
    let definitions = canonical.join("TestJobDefinitions.json");
    let declare = |jobs: &[&str]| {
        let jobs: Vec<_> = jobs
            .iter()
            .map(|id| json!({"id": id, "kind": "tests"}))
            .collect();
        seeddesk_atomic_file::write(
            &definitions,
            serde_json::to_vec(&json!({ "jobs": jobs })).unwrap(),
        )
        .unwrap();
    };
    declare(&["build", "tests"]);
    let cache = ReadCache::default();
    let first = read_with(&shared, &canonical, &[], &cache);
    assert_eq!(first.definitions.len(), 2);
    assert_eq!(cache.reads().0, 1);

    let again = read_with(&shared, &canonical, &[], &cache);
    assert_eq!(again.definitions, first.definitions);
    assert_eq!(cache.reads().0, 1, "nothing changed, nothing is read again");

    declare(&["build", "tests", "docs"]);
    assert_eq!(
        read_with(&shared, &canonical, &[], &cache)
            .definitions
            .len(),
        3
    );
    assert_eq!(cache.reads().0, 2);

    seeddesk_atomic_file::write(
        canonical.join("apps/notepad/TestJobDefinitions.json"),
        r#"{"jobs":[{"id":"tests-notepad","kind":"tests"}]}"#,
    )
    .unwrap();
    let with_app = read_with(&shared, &canonical, &[], &cache);
    assert_eq!(cache.reads().0, 3);
    assert_eq!(
        with_app.definitions.len(),
        4,
        "{:?}",
        with_app.definitions_error
    );
    read_with(&shared, &canonical, &[], &cache);
    assert_eq!(cache.reads().0, 3);
}

#[test]
fn the_ages_a_page_shows_move_on_with_each_reading() {
    let quiet = Snapshot {
        scheduler: Some(Err("unreadable".to_owned())),
        read_unix: 1000.0,
        ..Snapshot::default()
    };
    let later = Snapshot {
        read_unix: 1002.0,
        ..quiet.clone()
    };
    assert!(
        quiet.shows_the_same(&later, false),
        "nothing on the Running and Queue pages is timed from the reading"
    );
    assert!(
        !quiet.shows_the_same(&later, true),
        "the Scheduler tab says how long ago its observation was published"
    );
}

#[test]
fn ipc_job_stats_caches_by_history_revision_and_maps_wait_reasons_and_metadata() {
    use std::sync::atomic::AtomicU64;

    let temporary = tempfile::tempdir().unwrap();
    let shared = temporary.path();
    let socket = sdscheduler_ipc::repo_socket_path(shared);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let hist_rev = Arc::new(AtomicU64::new(5));
    let hist_rev_srv = Arc::clone(&hist_rev);
    let job_stats_calls = Arc::new(AtomicU64::new(0));
    let job_stats_calls_srv = Arc::clone(&job_stats_calls);
    let chat_hex = "0123456789abcdef0123456789abcdef";

    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut stream) = stream else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap();
            let rev = hist_rev_srv.load(Ordering::SeqCst);
            let reply = match req.get("command").and_then(Value::as_str) {
                Some("status") => json!({
                    "done": true,
                    "protocol_version": 1,
                    "revision": 100 + rev,
                    "history_revision": rev,
                    "features": ["job_stats", "history", "subscribe", "wait_reasons", "attempt_status"],
                    "slots": 3,
                    "draining": false,
                    "active": [
                        {
                            "id": 70,
                            "worktree": "/tmp/arbitrary-worktree",
                            "commit": "abc123",
                            "seconds": 12.0,
                            "jobs": {"running": 0, "waiting": 4},
                            "queued_jobs": ["tests-dep", "tests-prep", "tests-huge", "tests-cpu"],
                            "wait_reasons": {
                                "tests-dep": {
                                    "code": "dependency",
                                    "blocker_job": "build-core",
                                    "machines": [{"runner": "local", "code": "dependency", "blocker_job": "build-core"}]
                                },
                                "tests-prep": {
                                    "code": "preparing_workspace",
                                    "machines": [{"runner": "local", "code": "preparing_workspace"}]
                                },
                                "tests-huge": {
                                    "code": "capacity_memory",
                                    "machines": [{"runner": "local", "code": "capacity_memory"}]
                                },
                                "tests-cpu": {
                                    "code": "cpu",
                                    "machines": [{"runner": "local", "code": "cpu"}]
                                }
                            },
                            "priority": [0, 0, -11],
                            "queue": "main",
                            "chat_id": chat_hex,
                            "request_kind": "authoritative_gate"
                        },
                        {
                            "id": 71,
                            "worktree": "/tmp/hunt-tree",
                            "commit": "def456",
                            "seconds": 5.0,
                            "jobs": {"running": 0, "waiting": 1},
                            "queued_jobs": ["tests-flake"],
                            "priority": [0, -200],
                            "queue": "main",
                            "request_kind": "flake_hunt"
                        }
                    ],
                    "waiting": [],
                    "queues": {},
                    "runs": [],
                    "machines": []
                }),
                Some("job-stats") => {
                    job_stats_calls_srv.fetch_add(1, Ordering::SeqCst);
                    let secs = if rev == 5 { 42.0 } else { 55.0 };
                    json!({
                        "done": true,
                        "unchanged": false,
                        "history_revision": rev,
                        "jobs": {
                            "tests-cpu": {
                                "overall": {"runs": 4, "seconds": secs, "peak": 2048, "disk_peak": 1024},
                                "by_runner": {
                                    "local": {"runs": 4, "seconds": secs, "peak": 2048}
                                }
                            }
                        }
                    })
                }
                _ => json!({"done": true}),
            };
            let _ = stream.write_all(format!("{reply}\n").as_bytes());
        }
    });

    let cache = ReadCache::default();
    let snap1 = read_with(shared, shared, &[], &cache);
    assert_eq!(job_stats_calls.load(Ordering::SeqCst), 1);
    assert_eq!(snap1.measurements["tests-cpu"].seconds, Some(42.0));
    assert_eq!(
        snap1.venue_measurements["local"]["tests-cpu"].peak,
        Some(2048)
    );

    // Reading again at the same history_revision makes ZERO job-stats RPCs.
    let snap2 = read_with(shared, shared, &[], &cache);
    assert_eq!(job_stats_calls.load(Ordering::SeqCst), 1);
    assert_eq!(snap2.measurements["tests-cpu"].seconds, Some(42.0));

    hist_rev.store(6, Ordering::SeqCst);
    let snap3 = read_with(shared, shared, &[], &cache);
    assert_eq!(job_stats_calls.load(Ordering::SeqCst), 2);
    assert_eq!(snap3.measurements["tests-cpu"].seconds, Some(55.0));

    // Verify Fleet uses explicit chat_id/request_kind and structured wait_reasons.
    let fleet = snap3.fleet.as_ref().unwrap();
    assert_eq!(fleet.owners.len(), 2);
    assert_eq!(
        fleet.owners[0].kind,
        fleet::OwnerKind::Chat(chat_hex.to_owned())
    );
    assert_eq!(
        fleet.owners[0].waiting[0].waits,
        fleet::Waits::After("build-core".to_owned())
    );
    assert_eq!(fleet.owners[0].waiting[1].waits, fleet::Waits::Held);
    assert_eq!(fleet.owners[0].waiting[2].waits, fleet::Waits::NoMachine);
    assert_eq!(fleet.owners[0].waiting[3].waits, fleet::Waits::Next);
    assert!(fleet.owners[0].refusals.contains(&(
        "local".to_owned(),
        "resource_fit".to_owned(),
        Some("cpu".to_owned())
    )));
    assert_eq!(fleet.owners[1].kind, fleet::OwnerKind::FlakeHunt);

    stop.store(true, Ordering::SeqCst);
    let _ = std::os::unix::net::UnixStream::connect(&socket);
    let _ = handle.join();
}

#[test]
fn the_release_gates_checks_are_owned_by_the_release_gate() {
    assert_eq!(
        fleet::OwnerKind::of(Some(
            "release-gate:/shared/release-checks/worktrees/all-tests"
        )),
        fleet::OwnerKind::ReleaseGate
    );
    const { assert!(fleet::RELEASE_GATE > fleet::APP_REBUILD) };
}

#[test]
fn adhoc_runs_resolve_typical_from_history_key_and_kind_from_status() {
    let definitions = vec![Definition {
        id: "tests-core".to_owned(),
        kind: "tests".to_owned(),
        depends_on: Vec::new(),
    }];
    let measurements = BTreeMap::from([(
        "adhoc:fresh-install-arch-run-uninstall".to_owned(),
        Measurement {
            runs: Some(3),
            seconds: Some(1200.0),
            mean_seconds: Some(1260.0),
            ..Measurement::default()
        },
    )]);
    let machine_measurements = BTreeMap::from([(
        "local".to_owned(),
        BTreeMap::from([(
            "adhoc:fresh-install-arch-run-uninstall".to_owned(),
            Measurement {
                runs: Some(2),
                seconds: Some(1180.0),
                mean_seconds: Some(1210.0),
                ..Measurement::default()
            },
        )]),
    )]);
    let status = seeddesk_workflow::sdscheduler_ipc::OverallStatus {
        active: vec![
            seeddesk_workflow::sdscheduler_ipc::ActiveRequestStatus {
                id: 1,
                worktree: "/tmp/wt-arch".to_owned(),
                request_kind: Some("diagnostic".to_owned()),
                queued_jobs: vec!["fresh-install-run".to_owned()],
                queued_job_kinds: BTreeMap::from([(
                    "fresh-install-run".to_owned(),
                    "vm".to_owned(),
                )]),
                ..Default::default()
            },
            seeddesk_workflow::sdscheduler_ipc::ActiveRequestStatus {
                id: 2,
                worktree: "/tmp/wt-focused".to_owned(),
                request_kind: Some("diagnostic".to_owned()),
                ..Default::default()
            },
        ],
        waiting: vec![seeddesk_workflow::sdscheduler_ipc::WaitingRequestStatus {
            id: 3,
            worktree: "/tmp/wt-setup".to_owned(),
            jobs: 1,
            request_kind: Some("diagnostic".to_owned()),
            queued_jobs: vec!["vm-lab-setup".to_owned()],
            queued_job_kinds: BTreeMap::from([("vm-lab-setup".to_owned(), "build".to_owned())]),
            ..Default::default()
        }],
        runs: vec![
            seeddesk_workflow::sdscheduler_ipc::RunningJobStatus {
                request: 1,
                job: "fresh-install-run".to_owned(),
                history_key: Some("adhoc:fresh-install-arch-run-uninstall".to_owned()),
                kind: Some("vm".to_owned()),
                run: "r1".to_owned(),
                runner: "local".to_owned(),
                seconds: 600.0,
                ..Default::default()
            },
            seeddesk_workflow::sdscheduler_ipc::RunningJobStatus {
                request: 2,
                job: "focused".to_owned(),
                history_key: None,
                kind: Some("check".to_owned()),
                run: "r2".to_owned(),
                runner: "local".to_owned(),
                seconds: 5.0,
                ..Default::default()
            },
            seeddesk_workflow::sdscheduler_ipc::RunningJobStatus {
                request: 2,
                job: "tests-core".to_owned(),
                history_key: None,
                kind: None,
                run: "r3".to_owned(),
                runner: "local".to_owned(),
                seconds: 10.0,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let fleet = fleet::from_sdscheduler_status(
        &status,
        10_000.0,
        &definitions,
        &measurements,
        &machine_measurements,
    );
    assert_eq!(fleet.runs[0].name, "fresh-install-run");
    assert_eq!(fleet.runs[0].kind, "vm");
    assert_eq!(fleet.runs[0].typical, Some(1210.0));
    assert_eq!(fleet.runs[1].name, "focused");
    assert_eq!(fleet.runs[1].kind, "check");
    assert_eq!(fleet.runs[1].typical, None);
    assert_eq!(fleet.runs[2].name, "tests-core");
    assert_eq!(fleet.runs[2].kind, "tests");
    assert_eq!(fleet.owners[0].waiting[0].kind, "vm");
    assert_eq!(fleet.owners[2].waiting[0].kind, "build");
}

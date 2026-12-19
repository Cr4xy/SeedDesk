//! Synthetic Test Jobs panel fixtures shared by view tests and Mutator
//! frontend tests.
use super::*;
use crate::test_jobs::Definition;
use std::collections::BTreeMap;

/// A small tree: a hub, an ordinary file whose job needs a chain of builds,
/// a test file, a file no entry describes, and the configuration files.
pub fn catalog_fixture() -> Catalog {
    let definitions = br#"{
        "hub_files": ["Makefile"],
        "groups": {"all": ["build-a", "build-b", "tests-x", "tests-y", "vm-z", "fmt-q"]},
        "jobs": [
            {"id": "build-a", "kind": "build", "command": "true", "description": "Builds the first half.", "skip_hashing": true},
            {"id": "build-b", "kind": "build", "command": "true", "description": "Builds the second half on top of the first.", "skip_hashing": true, "depends_on": ["build-a"]},
            {"id": "fmt-q", "kind": "format", "command": "true", "description": "Checks formatting."},
            {"id": "tests-x", "kind": "tests", "command": "true", "description": "Runs the tests of x, which reads both halves the builds made, and says so at a length that has to wrap across several lines of any card narrower than a very wide window.", "depends_on": ["build-b"]},
            {"id": "tests-y", "kind": "tests", "command": "true", "description": "Runs the tests of y."},
            {"id": "vm-z", "kind": "vm", "command": "true", "description": "Boots a guest.", "depends_on": ["build-b"]}
        ]
    }"#;
    let files = [
        "Makefile",
        "TestJobDefinitions.json",
        "tjm.json",
        "src/tjm.json",
        "src/x.rs",
        "src/x_tests.rs",
        "src/unmapped.rs",
    ]
    .map(str::to_owned);
    let mappings: BTreeMap<String, Result<Vec<u8>, String>> = [
        (
            "tjm.json",
            br#"{"Makefile": {"jobs": ["@all"]}}"#.to_vec(),
        ),
        (
            "src/tjm.json",
            br#"{"x.rs": {"jobs": ["tests-x", "fmt-q"]}, "x_tests.rs": {"jobs": ["tests-x"], "flake": true}}"#
                .to_vec(),
        ),
    ]
    .into_iter()
    .map(|(path, document)| (path.to_owned(), Ok(document)))
    .collect();
    crate::test_jobs::catalog::resolve(definitions, &[], &files, &mappings).unwrap()
}

pub fn measured(seconds: f64, cores: f64, peak: u64, disk: u64) -> Measurement {
    Measurement {
        runs: Some(3),
        mean_seconds: Some(seconds),
        max_seconds: Some(seconds * 2.0),
        mean_average_cpus: Some(cores),
        max_average_cpus: Some(cores + 1.0),
        mean_peak: Some(peak as f64),
        max_peak: Some((peak * 2) as f64),
        mean_disk_rate: Some(disk as f64),
        max_disk_rate: Some((disk * 2) as f64),
        ..Measurement::default()
    }
}

pub const CHAT_IDENTITY: &str = "0123456789abcdef0123456789abcdef";

/// The jobs SeedDesk declares, with what was measured of three of them, and
/// the catalog of files and definitions, before the fleet scheduler is
/// selected.
pub fn fixture() -> TestJobsPanel {
    let snapshot = Snapshot {
        measurements: [
            ("a-fast".to_owned(), measured(1.0, 0.5, 1 << 20, 10)),
            ("b-slow".to_owned(), measured(900.0, 12.0, 6 << 30, 5 << 30)),
            (
                "c-hungry".to_owned(),
                measured(60.0, 2.0, 20 << 30, 1 << 20),
            ),
        ]
        .into_iter()
        .collect(),
        definitions: ["a-fast", "b-slow", "c-hungry", "d-new"]
            .map(|id| Definition {
                id: id.to_owned(),
                kind: "tests".to_owned(),
                depends_on: Vec::new(),
            })
            .to_vec(),
        ..Snapshot::default()
    };
    let mut panel = TestJobsPanel {
        snapshot: Some(snapshot),
        ..TestJobsPanel::default()
    };
    panel.adopt_catalog(Ok(catalog_fixture()));
    panel
}

pub fn window_fixture() -> TestJobsPanel {
    let declared = fixture().snapshot.expect("the fixture holds a reading");
    let mut panel = fleet_fixture(TestJobsTab::Running);
    let snapshot = panel
        .snapshot
        .as_mut()
        .expect("the fleet fixture holds a reading");
    snapshot.measurements = declared.measurements;
    snapshot.definitions = declared.definitions;
    panel.adopt_catalog(Ok(catalog_fixture()));
    panel
}

pub fn with_chat_runs(mut panel: TestJobsPanel, extra: usize) -> TestJobsPanel {
    use crate::test_jobs::fleet::{FleetRun, OwnerKind, RunState};
    let fleet = panel
        .snapshot
        .as_mut()
        .and_then(|snapshot| snapshot.fleet.as_mut())
        .expect("the window fixture holds the fleet's work");
    let owner = fleet
        .owners
        .iter()
        .position(|owner| owner.kind == OwnerKind::Chat(CHAT_IDENTITY.to_owned()))
        .expect("the chat has work");
    fleet.owners[owner].running += extra;
    fleet.runs.extend((0..extra).map(|slot| FleetRun {
        owner,
        name: format!("tests-extra-{slot}"),
        kind: "tests".to_owned(),
        machine: LOCAL_VENUE.to_owned(),
        state: RunState::Running,
        started_unix: Some(875.0),
        cpus: Some(3.5),
        memory: Some(1 << 30),
        typical: None,
    }));
    panel
}

pub fn titles(identity: &str) -> Option<String> {
    (identity == CHAT_IDENTITY).then(|| "Add a Test Jobs overview".to_owned())
}

pub fn on(tab: TestJobsTab) -> TestJobsPanel {
    TestJobsPanel { tab, ..fixture() }
}

pub fn empty_scheduler_status() -> seeddesk_workflow::sdscheduler_ipc::OverallStatus {
    seeddesk_workflow::sdscheduler_ipc::OverallStatus {
        protocol_version: 1,
        slots: 2,
        ..Default::default()
    }
}

/// Synthetic fleet snapshot: a Priority chat running locally and waiting for room, Merge Manager
/// building on "builder",
/// an ordinary chat with server-refused ready jobs plus a blocked job, and an unoffered Flake hunt
/// VM job.
pub fn fleet_fixture(tab: TestJobsTab) -> TestJobsPanel {
    use crate::test_jobs::fleet::{
        Fleet, FleetJob, FleetMachine, FleetOwner, FleetRun, OwnerKind, RunState, Waits,
    };
    let server = crate::gate_runners::venue("builder");
    let owner = |kind: OwnerKind,
                 standing: Option<(i64, Option<u64>)>,
                 running: usize,
                 waiting: Vec<FleetJob>| FleetOwner {
        requester: match &kind {
            OwnerKind::Chat(identity) => identity.clone(),
            OwnerKind::MergeManager => "merge-manager:validations:abc".to_owned(),
            OwnerKind::FlakeHunt => format!("hunt:{}:{}", "c".repeat(64), "d".repeat(32)),
            _ => String::new(),
        },
        kind,
        label: None,
        standing,
        revision: None,
        repositories: Vec::new(),
        arrived: Some(10.0),
        running,
        held_captures: 0,
        possible_copies: 0,
        possible_rebuilds: 0,
        waiting,
        refusals: Vec::new(),
    };
    let anywhere = vec![LOCAL_VENUE.to_owned(), server.clone()];
    let job = |name: &str, kind: &str, waits: Waits| FleetJob {
        name: name.to_owned(),
        kind: kind.to_owned(),
        machines: if waits == Waits::NoMachine {
            Vec::new()
        } else {
            anywhere.clone()
        },
        waits,
    };
    let mut chat = owner(
        OwnerKind::Chat(CHAT_IDENTITY.to_owned()),
        Some((2, Some(3))),
        0,
        vec![
            job("check-chat-b", "check", Waits::Next),
            job("tests-chat-a", "tests", Waits::Ready),
            job("vm-chat-d", "vm", Waits::After("build-chat-c".to_owned())),
        ],
    );
    chat.refusals = vec![(server.clone(), "cpu_busy_target".to_owned(), None)];
    let fleet = Fleet {
        room_queue_complete: true,
        owners: vec![
            owner(
                OwnerKind::Chat(PRIORITY_IDENTITY.to_owned()),
                Some((0, None)),
                1,
                vec![job("tests-priority-b", "tests", Waits::Next)],
            ),
            owner(OwnerKind::MergeManager, None, 1, Vec::new()),
            chat,
            owner(
                OwnerKind::FlakeHunt,
                None,
                0,
                vec![job("vm-hunt", "vm", Waits::NoMachine)],
            ),
        ],
        runs: vec![
            FleetRun {
                owner: 0,
                name: "tests-priority-a".to_owned(),
                kind: "tests".to_owned(),
                machine: LOCAL_VENUE.to_owned(),
                state: RunState::Running,
                started_unix: Some(900.0),
                cpus: Some(3.5),
                memory: Some(2 << 30),
                typical: Some(200.0),
            },
            FleetRun {
                owner: 1,
                name: "build-manager".to_owned(),
                kind: "build".to_owned(),
                machine: server.clone(),
                state: RunState::Starting,
                started_unix: Some(990.0),
                cpus: None,
                memory: None,
                typical: None,
            },
        ],
        machines: vec![
            FleetMachine {
                venue: LOCAL_VENUE.to_owned(),
                ready: true,
                state: Some("evaluated_holds".to_owned()),
                holds: vec!["person_network_active".to_owned()],
                runs: 1,
                cpus_busy: Some(9.5),
                cpus: Some(32.0),
                memory_used: Some(34 << 30),
                memory_total: Some(64 << 30),
                ..Default::default()
            },
            FleetMachine {
                venue: server,
                ready: true,
                state: Some("evaluated_holds".to_owned()),
                runs: 1,
                ..Default::default()
            },
        ],
        granted: None,
    };
    TestJobsPanel {
        tab,
        snapshot: Some(Snapshot {
            scheduler: Some(Ok(empty_scheduler_status())),
            fleet: Some(fleet),
            servers: vec![crate::gate_runners::ListedServer::new("builder")],
            read_unix: 1000.0,
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub const PRIORITY_IDENTITY: &str = "fedcba9876543210fedcba9876543210";

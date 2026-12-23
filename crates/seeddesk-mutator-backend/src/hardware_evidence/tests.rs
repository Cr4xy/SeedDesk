use super::*;
use crate::test_git::git_in;
use serde_json::{json, Value};

const OLD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const RUN: &str = "11111111-1111-4111-8111-111111111111";
const LATER_RUN: &str = "22222222-2222-4222-8222-222222222222";
const DP: &str = "card1_dp_1";

/// One snapshot of `build` in the schema the broker writes, with an idle interval.
fn snapshot(run: &str, sequence: u64, build: &str) -> Value {
    json!({
        "schema": SNAPSHOT_SCHEMA,
        "sequence": sequence,
        "run_id": run,
        "broker_build_id": build,
        "generation_build_id": build,
        "generation_candidate_id": format!("candidate-{build}"),
        "captured_unix_seconds": 1_000 + sequence * 10,
        "session_uptime_seconds": sequence * 10,
        "interval_seconds": 10.0,
        "graphics": {
            "devices": [{
                "driver": "amdgpu",
                "renderer": {
                    "transport": "dma_buf_sync_file", "build_id": build, "device": "0000:01:00.0"
                },
            }],
            "displays": [{
                "output": DP, "width": 3840, "height": 2160, "refresh_mhz": 144_000, "device": 0,
            }],
        },
        "interval": {"phases": {}, "counters": {}, "outputs": {}},
        // Read by nobody here: an older build's work is still in it.
        "session": {
            "counters": {"xwayland_dmabuf_commits_explicit": 900_u64,
                "xwayland_dmabuf_commits_implicit": 900_u64},
            "outputs": {"card1_dp_1.daemon_page_flips": {"count": 900_u64},
                "card1_dp_1.broker_frames.buffer_layout": {"count": 900_u64}},
        },
    })
}

fn count(mut snapshot: Value, key: &str, count: u64) -> Value {
    snapshot["interval"]["outputs"][format!("{DP}.{key}")] = json!({"count": count});
    snapshot
}

fn counter(mut snapshot: Value, counter: Counter, count: u64) -> Value {
    snapshot["interval"]["counters"][counter.name()] = json!(count);
    snapshot
}

/// An interval in which the daemon drew and every frame reached the display.
fn working(run: &str, sequence: u64, build: &str) -> Value {
    count(
        count(snapshot(run, sequence, build), DAEMON_FRAME, 500),
        DAEMON_PAGE_FLIPS,
        500,
    )
}

fn judged(snapshots: &[Value], crashes: &CrashReports) -> HardwareEvidence {
    let lines = snapshots
        .iter()
        .map(|snapshot| format!("{snapshot}\n"))
        .collect::<String>();
    evaluate(&parse_records(lines.as_bytes()), crashes)
}

fn observed(snapshots: &[Value]) -> ObservedBuild {
    let no_crash = CrashReports {
        read: true,
        reports: Vec::new(),
    };
    match judged(snapshots, &no_crash) {
        HardwareEvidence::Observed(build) => *build,
        absent @ HardwareEvidence::Absent(_) => panic!("{absent:?}"),
    }
}

#[test]
fn completed_flips_on_a_real_card_prove_the_screens_of_the_build_that_showed_them() {
    let mut last = count(working(RUN, 3, NEW), "broker_frames.held_desktop", 7);
    // A second graphics card without a display needs no renderer.
    last["graphics"]["devices"]
        .as_array_mut()
        .unwrap()
        .push(json!({"driver": "i915", "renderer": {"transport": "broker_only"}}));
    let build = observed(&[snapshot(RUN, 1, NEW), working(RUN, 2, NEW), last]);
    assert_eq!(build.broker, NEW);
    assert_eq!(build.renderers, [NEW]);
    assert_eq!(build.recorded_seconds, 30);
    assert_eq!(build.left_out, 0);
    let screens = &build.screens;
    assert_eq!(screens.verdict, Verdict::Proven);
    assert_eq!(
        screens.graphics,
        [GraphicsEvidence {
            driver: "amdgpu".to_owned(),
            transport: Some(RendererTransport::DmaBufSyncFile),
        }]
    );
    let [display] = &screens.displays[..] else {
        panic!("{:?}", screens.displays);
    };
    assert_eq!((display.flips, display.drawn), (1_000, 1_000));
    assert_eq!((display.width, display.refresh_mhz), (3840, 144_000));
    // A transition the broker draws by design is told, and is no failure.
    assert_eq!(screens.expected_fallbacks(), 7);
    assert!(screens.fallbacks.is_empty());
    assert_eq!(build.crashes.verdict, Verdict::Proven);
    assert!(!build.has_problem());
}

#[test]
fn an_older_build_s_work_never_counts_for_a_newer_one() {
    // The older build showed pictures and kept Xwayland in step; the newer one's session totals
    // still say so, and its own intervals do not.
    let older = [
        snapshot(RUN, 1, OLD),
        counter(
            working(RUN, 2, OLD),
            Counter::XwaylandDmabufCommitsExplicit,
            40,
        ),
    ];
    let mut reload = counter(
        working(RUN, 3, NEW),
        Counter::XwaylandDmabufCommitsExplicit,
        60,
    );
    reload["interval"]["phases"]["generation_reload"] = json!({"count": 1});
    let build = observed(&[&older[..], &[reload.clone(), snapshot(RUN, 4, NEW)]].concat());
    assert_eq!(build.generation, NEW);
    assert_eq!(build.screens.verdict, Verdict::NoEvidence);
    assert!(build.screens.displays.is_empty());
    assert_eq!(build.xwayland, XwaylandEvidence::default());
    // The interval of the reload holds both builds' work, so it proves nothing for either.
    assert_eq!((build.left_out, build.recorded_seconds), (1, 10));
    assert!(!build.left_out_problem);

    // Even without the reload's own trace, a changed build alone leaves the interval out.
    reload["interval"]["phases"] = json!({});
    let build = observed(&[&older[..], &[reload]].concat());
    assert_eq!(build.screens.verdict, Verdict::NoEvidence);
    assert_eq!(build.left_out, 1);

    // A gap in the record may hide a reload.
    let build = observed(&[snapshot(RUN, 1, NEW), working(RUN, 3, NEW)]);
    assert_eq!(build.screens.verdict, Verdict::NoEvidence);

    // So does a reload away from a build and back within one interval.
    let mut away_and_back = working(RUN, 2, NEW);
    away_and_back["interval"]["phases"]["generation_reload"] = json!({"count": 2});
    let build = observed(&[snapshot(RUN, 1, NEW), away_and_back]);
    assert_eq!(build.screens.verdict, Verdict::NoEvidence);
}

#[test]
fn a_renderer_still_running_from_the_build_before_proves_nothing_for_the_new_one() {
    let with_renderer = |mut snapshot: Value, build: &str| {
        snapshot["graphics"]["devices"][0]["renderer"]["build_id"] = json!(build);
        snapshot
    };
    let build = observed(&[
        snapshot(RUN, 1, NEW),
        with_renderer(working(RUN, 2, NEW), OLD),
        with_renderer(working(RUN, 3, NEW), OLD),
        with_renderer(working(RUN, 4, NEW), NEW),
        snapshot(RUN, 5, NEW),
    ]);
    assert_eq!(build.renderers, [NEW]);
    assert_eq!(build.screens.verdict, Verdict::NoEvidence);
    assert_eq!(build.left_out, 3);
}

#[test]
fn a_failure_shows_however_short_the_uptime_was() {
    let started = || snapshot(RUN, 1, NEW);
    // Ten seconds of use, most of it good.
    let layout = observed(&[
        started(),
        count(working(RUN, 2, NEW), "broker_frames.buffer_layout", 1),
    ]);
    assert_eq!(layout.recorded_seconds, 20);
    assert_eq!(layout.screens.verdict, Verdict::Problem);
    assert_eq!(
        layout.screens.fallbacks,
        BTreeMap::from([(FallbackCause::WindowPicture, 1)])
    );
    assert!(layout.has_problem());

    let failed = observed(&[
        started(),
        count(working(RUN, 2, NEW), "broker_frames.daemon_failed", 3),
    ]);
    assert_eq!(failed.screens.verdict, Verdict::Problem);
    assert_eq!(failed.crashes.verdict, Verdict::Problem);
    assert_eq!(failed.crashes.renderer_failures, 3);

    // A reason only a newer broker knows is not waved through.
    let unknown = observed(&[
        started(),
        count(working(RUN, 2, NEW), "broker_frames.not_yet_named", 1),
    ]);
    assert_eq!(
        unknown.screens.fallbacks,
        BTreeMap::from([(FallbackCause::Unknown, 1)])
    );

    // One bad interval outweighs the good ones around it.
    let once = observed(&[
        started(),
        count(working(RUN, 2, NEW), "broker_frames.flip_refused", 1),
        working(RUN, 3, NEW),
        working(RUN, 4, NEW),
    ]);
    assert_eq!(once.screens.verdict, Verdict::Problem);

    // A failure in the interval of a reload may be either build's, and is said all the same.
    let mut reload = count(snapshot(RUN, 3, NEW), "broker_frames.device_lost", 1);
    reload["interval"]["phases"]["generation_reload"] = json!({"count": 1});
    let unclear = observed(&[snapshot(RUN, 1, OLD), snapshot(RUN, 2, OLD), reload]);
    assert_eq!(unclear.screens.verdict, Verdict::NoEvidence);
    assert!(unclear.left_out_problem && unclear.has_problem());
}

#[test]
fn frames_drawn_and_never_shown_are_a_failure_and_one_still_on_its_way_is_not() {
    let drawn = |sequence, frames| count(snapshot(RUN, sequence, NEW), DAEMON_FRAME, frames);
    let missing = |snapshots: &[Value]| {
        let build = observed(snapshots);
        let missing = build.screens.displays[0].missing_flips;
        assert_eq!(missing, build.screens.verdict == Verdict::Problem);
        missing
    };
    assert!(missing(&[snapshot(RUN, 1, NEW), drawn(2, 600)]));
    assert!(!missing(&[snapshot(RUN, 1, NEW), drawn(2, 1)]));
    let shown = count(snapshot(RUN, 3, NEW), DAEMON_PAGE_FLIPS, 1);
    assert!(!missing(&[snapshot(RUN, 1, NEW), drawn(2, 1), shown]));
    // A whole further interval without its flip: the display took the frame and never showed it.
    assert!(missing(&[
        snapshot(RUN, 1, NEW),
        drawn(2, 1),
        snapshot(RUN, 3, NEW)
    ]));

    // A display only the broker drew, by design, was never the daemon's to show.
    let rotated = observed(&[
        snapshot(RUN, 1, NEW),
        count(snapshot(RUN, 2, NEW), "broker_frames.rotated", 400),
    ]);
    assert_eq!(rotated.screens.verdict, Verdict::NoEvidence);
    assert_eq!(rotated.screens.expected_fallbacks(), 400);
}

#[test]
fn xwayland_has_its_own_verdict_and_silence_is_no_proof() {
    let verdict = |explicit, implicit| {
        let build = observed(&[
            snapshot(RUN, 1, NEW),
            counter(
                counter(
                    working(RUN, 2, NEW),
                    Counter::XwaylandDmabufCommitsExplicit,
                    explicit,
                ),
                Counter::XwaylandDmabufCommitsImplicit,
                implicit,
            ),
        ]);
        assert_eq!(build.screens.verdict, Verdict::Proven);
        assert_eq!(
            (build.xwayland.explicit, build.xwayland.implicit),
            (explicit, implicit)
        );
        build.xwayland.verdict
    };
    assert_eq!(verdict(0, 0), Verdict::NoEvidence);
    assert_eq!(verdict(250, 0), Verdict::Proven);
    assert_eq!(verdict(250, 1), Verdict::Problem);
    assert_eq!(verdict(0, 1), Verdict::Problem);
}

#[test]
fn an_older_record_without_flips_proves_and_accuses_nothing() {
    let legacy = |mut snapshot: Value| {
        snapshot["graphics"]["devices"][0]
            .as_object_mut()
            .unwrap()
            .remove("renderer");
        snapshot["graphics"]["displays"][0]
            .as_object_mut()
            .unwrap()
            .remove("device");
        snapshot
    };
    let frames = |sequence| count(snapshot(RUN, sequence, NEW), DAEMON_FRAME, 600);
    let build = observed(&[
        legacy(snapshot(RUN, 1, NEW)),
        legacy(frames(2)),
        legacy(frames(3)),
    ]);
    let screens = &build.screens;
    assert!(!screens.flips_recorded);
    assert_eq!(screens.verdict, Verdict::NoEvidence);
    assert_eq!(
        (screens.displays[0].drawn, screens.displays[0].flips),
        (1_200, 0)
    );
    assert!(!screens.displays[0].missing_flips);
    assert_eq!(screens.graphics[0].transport, None);
    assert!(build.renderers.is_empty());
    // What such a record does count still fails at once.
    let build = observed(&[
        legacy(snapshot(RUN, 1, NEW)),
        legacy(count(frames(2), "broker_frames.buffer_layout", 2)),
    ]);
    assert_eq!(build.screens.verdict, Verdict::Problem);
}

#[test]
fn private_intervals_and_virtual_machines_are_no_evidence() {
    let mut locked = snapshot(RUN, 2, NEW);
    locked["private"] = json!(true);
    let build = observed(&[snapshot(RUN, 1, NEW), locked, working(RUN, 3, NEW)]);
    // The interval after an unlock follows a snapshot of the same builds, so it counts.
    assert_eq!(build.screens.verdict, Verdict::Proven);
    assert_eq!((build.recorded_seconds, build.left_out), (20, 0));

    let mut virtual_machine = working(RUN, 1, NEW);
    virtual_machine["graphics"]["devices"][0]["driver"] = json!("virtio_gpu");
    let absent = judged(&[virtual_machine.clone()], &CrashReports::default());
    assert_eq!(absent, HardwareEvidence::Absent(Absence::NoGraphicsCard));
    // A later record without a graphics card does not hide the build seen on one.
    virtual_machine["run_id"] = json!(LATER_RUN);
    let build = observed(&[working(RUN, 1, OLD), virtual_machine]);
    assert_eq!(build.broker, OLD);
}

#[test]
fn only_crashes_of_the_observed_build_or_a_later_start_count_against_it() {
    let judge = |run: &str, build: &str, launched| {
        let crashes = CrashReports {
            read: true,
            reports: vec![CrashReport {
                run_id: run.to_owned(),
                build_id: build.to_owned(),
                launch_unix_seconds: launched,
            }],
        };
        match judged(&[snapshot(RUN, 1, NEW), working(RUN, 2, NEW)], &crashes) {
            HardwareEvidence::Observed(build) => build.crashes,
            absent @ HardwareEvidence::Absent(_) => panic!("{absent:?}"),
        }
    };
    let another = judge(LATER_RUN, OLD, 10);
    assert_eq!((another.verdict, another.broker), (Verdict::Proven, 0));
    // The same build in another run, and this run where the report names no build.
    for crashed in [
        judge(LATER_RUN, NEW, 10),
        judge(RUN, "unidentified-build", 10),
    ] {
        assert_eq!((crashed.verdict, crashed.broker), (Verdict::Problem, 1));
    }
    // A build that crashed before it recorded anything would otherwise never be mentioned.
    let later = judge(LATER_RUN, "c", 5_000);
    assert_eq!(later.verdict, Verdict::Problem);
    assert!(later.later_start && later.broker == 0);

    let unread = judged(&[working(RUN, 1, NEW)], &CrashReports::default());
    let HardwareEvidence::Observed(build) = unread else {
        panic!("{unread:?}");
    };
    assert_eq!(build.crashes.verdict, Verdict::NoEvidence);
}

/// A repository whose commits change, in turn, a hardware file, a test beside
/// it and an unrelated file.
fn repository(root: &Path) -> [String; 4] {
    git_in(root, &["init", "-q", "-b", "main"]);
    let hardware = root.join("src/compositor/hardware");
    fs::create_dir_all(&hardware).unwrap();
    fs::create_dir_all(root.join("crates/seeddesk-core/src")).unwrap();
    let commit = |path: &str, text: &str| {
        seeddesk_atomic_file::write(root.join(path), text).unwrap();
        git_in(root, &["add", "-A"]);
        git_in(root, &["commit", "-q", "-m", path]);
        git_in(root, &["rev-parse", "HEAD"])
    };
    [
        commit("src/compositor/hardware/outputs.rs", "one"),
        commit("crates/seeddesk-core/src/renderer_protocol.rs", "two"),
        commit("src/compositor/hardware/outputs_tests.rs", "three"),
        commit("README.md", "four"),
    ]
}

fn sources(root: &Path) -> Sources {
    let sources = Sources {
        performance: root.join("performance"),
        reports: root.join("reports"),
    };
    fs::create_dir_all(&sources.performance).unwrap();
    sources
}

fn read(reader: &mut Reader, repository: &Path, canonical: &str) -> ObservedBuild {
    match reader.read(repository, Some(canonical)) {
        HardwareEvidence::Observed(build) => *build,
        absent @ HardwareEvidence::Absent(_) => panic!("{absent:?}"),
    }
}

#[test]
fn a_build_behind_canonical_stays_shown_and_names_the_hardware_code_changed_since() {
    let root = tempfile::tempdir().unwrap();
    let repository_root = root.path().join("repository");
    fs::create_dir_all(&repository_root).unwrap();
    let [first, second, third, newest] = repository(&repository_root);
    let sources = sources(root.path());
    let record = |build: &str| {
        let lines = [snapshot(RUN, 1, build), working(RUN, 2, build)]
            .map(|snapshot| format!("{snapshot}\n"))
            .concat();
        seeddesk_atomic_file::write(sources.performance.join(HISTORY_FILE), lines).unwrap();
    };
    let mut reader = Reader::over(sources.clone());
    for (seen, freshness) in [
        (
            first.as_str(),
            Freshness::Another {
                changed: vec!["crates/seeddesk-core/src/renderer_protocol.rs".to_owned()],
            },
        ),
        // Tests beside the code change nothing that reaches a display.
        (
            &second,
            Freshness::Another {
                changed: Vec::new(),
            },
        ),
        (
            &third,
            Freshness::Another {
                changed: Vec::new(),
            },
        ),
        (&newest, Freshness::Newest),
        // Neither a build with changes no commit holds nor a commit Git does not have compares.
        (&format!("{newest}-dirty"), Freshness::Unknown),
        (OLD, Freshness::Unknown),
    ] {
        record(seen);
        let build = read(&mut reader, &repository_root, &newest);
        assert_eq!(
            (build.broker.as_str(), &build.freshness),
            (seen, &freshness)
        );
        assert_eq!(build.screens.verdict, Verdict::Proven);
    }
    // Canonical moving on changes the answer about the same record.
    record(&second);
    let build = read(&mut reader, &repository_root, &second);
    assert_eq!(build.freshness, Freshness::Newest);
    let build = read(&mut reader, &repository_root, &newest);
    assert_ne!(build.freshness, Freshness::Newest);
}

#[test]
fn missing_empty_and_damaged_records_are_said_to_be_missing() {
    let root = tempfile::tempdir().unwrap();
    let nowhere = Sources {
        performance: root.path().join("absent"),
        reports: root.path().join("absent-reports"),
    };
    let nothing = HardwareEvidence::Absent(Absence::NothingRecorded);
    assert_eq!(Reader::over(nowhere).read(root.path(), None), nothing);

    let sources = sources(root.path());
    let history = sources.performance.join(HISTORY_FILE);
    let mut reader = Reader::over(sources.clone());
    seeddesk_atomic_file::write(&history, "").unwrap();
    assert_eq!(reader.read(root.path(), None), nothing);

    // A line cut short and one of another schema are passed over, not the file with them.
    let mut other_schema = working(LATER_RUN, 9, OLD);
    other_schema["schema"] = json!(SNAPSHOT_SCHEMA + 1);
    let whole = working(RUN, 1, NEW);
    seeddesk_atomic_file::write(
        &history,
        format!("{{\"schema\": 8, \"seq\n{whole}\n{other_schema}\n"),
    )
    .unwrap();
    let build = read(&mut reader, root.path(), NEW);
    assert_eq!(build.broker, NEW);
    assert!(!build.crashes.reports_read);
    assert_eq!(build.crashes.verdict, Verdict::NoEvidence);

    // What is no file at all is unreadable rather than empty.
    fs::remove_file(&history).unwrap();
    fs::create_dir(&history).unwrap();
    assert_eq!(
        reader.read(root.path(), None),
        HardwareEvidence::Absent(Absence::Unreadable)
    );
}

#[test]
fn a_rotated_history_and_the_newest_snapshot_read_as_one_record() {
    let root = tempfile::tempdir().unwrap();
    let sources = sources(root.path());
    let write = |name: &str, snapshots: &[Value]| {
        let lines = snapshots
            .iter()
            .map(|snapshot| format!("{snapshot}\n"))
            .collect::<String>();
        seeddesk_atomic_file::write(sources.performance.join(name), lines).unwrap();
    };
    write(
        PREVIOUS_HISTORY_FILE,
        &[snapshot(RUN, 1, NEW), working(RUN, 2, NEW)],
    );
    write(HISTORY_FILE, &[working(RUN, 3, NEW)]);
    // The newest snapshot repeats the history's last line, and counts once.
    write(CURRENT_FILE, &[working(RUN, 3, NEW)]);
    let mut reader = Reader::over(sources.clone());
    let build = read(&mut reader, root.path(), NEW);
    assert_eq!(build.screens.displays[0].flips, 1_000);
    assert_eq!(build.recorded_seconds, 30);

    // The next one is read before the history has it.
    write(CURRENT_FILE, &[working(RUN, 4, NEW)]);
    assert_eq!(
        read(&mut reader, root.path(), NEW).screens.displays[0].flips,
        1_500
    );

    // A crash report whose summary is missing still names its run.
    fs::create_dir_all(sources.reports.join(RUN)).unwrap();
    fs::create_dir_all(sources.reports.join("not-a-run")).unwrap();
    let build = read(&mut reader, root.path(), NEW);
    assert_eq!(build.crashes.broker, 1);
    assert!(build.has_problem());
}

/// The broker's own writer and this reader agree on every name between them.
#[test]
fn the_broker_s_own_snapshots_read_as_evidence() {
    use seeddesk_core::{
        performance::{
            recorder, ActiveRendererReport, DisplayReport, GraphicsReport, RenderDeviceReport,
            SnapshotContext, Writer,
        },
        renderer_protocol::{RendererPassTimings, TransportKind},
    };
    let root = tempfile::tempdir().unwrap();
    let sources = sources(root.path());
    let context = SnapshotContext {
        run_id: RUN.to_owned(),
        broker_build_id: NEW.to_owned(),
        generation_build_id: NEW.to_owned(),
        generation_candidate_id: "candidate".to_owned(),
        graphics: GraphicsReport {
            devices: vec![RenderDeviceReport {
                driver: "nvidia-drm".to_owned(),
                renderer: Some(ActiveRendererReport::of_daemon(
                    TransportKind::DmaBufSyncFile,
                    NEW,
                    "0000:01:00.0",
                )),
                ..RenderDeviceReport::default()
            }],
            displays: vec![DisplayReport {
                output: DP.to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                device: Some(0),
                ..DisplayReport::default()
            }],
        },
        ..SnapshotContext::default()
    };
    let mut writer = Writer::create(&sources.performance).unwrap();
    recorder().record_daemon_frame(DP, true, &RendererPassTimings::default());
    recorder().record_daemon_page_flip(DP);
    recorder().count(Counter::XwaylandDmabufCommitsExplicit, 4);
    writer.capture_and_write(&context).unwrap();
    let build = read(&mut Reader::over(sources), root.path(), NEW);
    assert_eq!(build.freshness, Freshness::Newest);
    assert_eq!(build.renderers, [NEW]);
    assert_eq!(build.screens.verdict, Verdict::Proven);
    assert_eq!(
        (
            build.screens.displays[0].flips,
            build.screens.displays[0].drawn
        ),
        (1, 1)
    );
    assert_eq!(
        build.screens.graphics[0].transport,
        Some(RendererTransport::DmaBufSyncFile)
    );
    assert_eq!(build.xwayland.verdict, Verdict::Proven);
}

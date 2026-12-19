use super::{acceptable, component, End, Kept, Sink, TEST_BYTES};
use std::path::{Path, PathBuf};

fn job_run() -> (tempfile::TempDir, PathBuf) {
    let checkout = tempfile::tempdir().expect("a fixture checkout");
    let root = checkout
        .path()
        .join(".artifacts/test-jobs/runs/fixture/1/failure-evidence");
    std::fs::create_dir_all(&root).expect("the job run's evidence directory");
    (checkout, root)
}

fn opened(root: &Path) -> Sink {
    Sink::open(
        Some(root.to_owned()),
        "media::tests::a fixture/test".to_owned(),
    )
    .expect("open the test's sink")
}

#[test]
fn only_a_job_runs_directory_below_artifacts_receives_evidence() {
    assert!(acceptable(Path::new(
        "/c/.artifacts/test-jobs/runs/job/1/failure-evidence"
    )));
    for refused in [
        "relative/.artifacts/evidence",
        "/c/.artifacts",
        "/c/artifacts/evidence",
        "/c/.artifacts/../escaped",
        "/tmp/evidence",
    ] {
        assert!(!acceptable(Path::new(refused)), "{refused}");
    }
    let unnamed = Sink::open(None, "test".to_owned())
        .err()
        .expect("no directory");
    assert!(
        unnamed.contains("only a Test Job's run keeps evidence"),
        "{unnamed}"
    );
    let outside = Sink::open(Some("/tmp/evidence".into()), "test".to_owned())
        .err()
        .expect("refused");
    assert!(
        outside.contains("not below a checkout's .artifacts/"),
        "{outside}"
    );
}

#[test]
fn each_failing_test_gets_a_new_bounded_directory_named_for_it() {
    let (_checkout, root) = job_run();
    let first = opened(&root);
    let second = opened(&root);
    assert_ne!(first.directory(), second.directory());
    for sink in [&first, &second] {
        assert_eq!(sink.directory().parent(), Some(root.as_path()));
        let name = sink.directory().file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("media.tests.a_fixture_test-"), "{name}");
        assert!(sink.directory().is_dir());
    }
    assert_eq!(component(&"ä".repeat(500)).len(), 120);
}

#[test]
fn copies_keep_their_declared_end_and_record_any_truncation() {
    let (_checkout, root) = job_run();
    let mut sink = opened(&root);
    let bytes = (0..=255u8).collect::<Vec<_>>();
    assert_eq!(
        sink.keep_bytes("head.pcm", &bytes, 16, End::Head).unwrap(),
        Kept {
            file: "head.pcm".to_owned(),
            source_bytes: 256,
            kept_bytes: 16,
            truncated: Some(End::Head),
        }
    );
    assert_eq!(
        std::fs::read(sink.directory().join("head.pcm")).unwrap(),
        &bytes[..16]
    );
    let log = root.join("source.log");
    seeddesk_atomic_file::write(&log, &bytes).unwrap();
    let tail = sink.keep_file("tail.log", &log, 10, End::Tail).unwrap();
    assert_eq!(tail.truncated, Some(End::Tail));
    assert_eq!(
        std::fs::read(sink.directory().join("tail.log")).unwrap(),
        &bytes[246..]
    );
    let whole = sink.keep_file("whole.log", &log, 1024, End::Tail).unwrap();
    assert_eq!((whole.kept_bytes, whole.truncated), (256, None));
    assert_eq!(sink.remaining(), TEST_BYTES - 16 - 10 - 256);
}

#[test]
fn the_tests_budget_bounds_every_copy_together_and_names_what_it_left_out() {
    let (_checkout, root) = job_run();
    let mut sink = opened(&root);
    sink.used = TEST_BYTES - 100;
    let kept = sink
        .keep_bytes("last.pcm", &[7; 300], 1024, End::Head)
        .unwrap();
    assert_eq!((kept.kept_bytes, kept.truncated), (100, Some(End::Head)));
    assert_eq!(sink.remaining(), 0);
    let empty = sink
        .keep_bytes("after.pcm", &[7; 10], 1024, End::Head)
        .unwrap();
    assert_eq!((empty.kept_bytes, empty.truncated), (0, Some(End::Head)));
    assert_eq!(sink.omitted.len(), 2);
    assert!(
        sink.omitted[0].contains("last.pcm: 200 bytes beyond"),
        "{:?}",
        sink.omitted
    );
}

#[test]
fn file_names_are_plain_unique_and_never_the_manifest() {
    let (_checkout, root) = job_run();
    let mut sink = opened(&root);
    sink.keep_bytes("one.log", b"one", 16, End::Tail).unwrap();
    for refused in [
        "one.log",
        "manifest.json",
        "../escape",
        "a/b",
        "",
        ".hidden",
        "with space",
    ] {
        assert!(
            sink.keep_bytes(refused, b"x", 16, End::Tail).is_err(),
            "{refused:?}"
        );
    }
}

#[test]
fn the_manifest_names_the_test_its_files_omissions_and_facts_and_stays_bounded() {
    let (_checkout, root) = job_run();
    let mut sink = opened(&root);
    sink.keep_bytes("capture.pcm", &[1; 64], 32, End::Head)
        .unwrap();
    sink.omit("observer: absent");
    sink.write_manifest(serde_json::json!({"stage": "connected"}))
        .unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(sink.directory().join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["schema"], 1);
    assert_eq!(manifest["test"], "media::tests::a fixture/test");
    assert_eq!(manifest["byte_limit"], TEST_BYTES);
    assert_eq!(manifest["files"][0]["file"], "capture.pcm");
    assert_eq!(manifest["files"][0]["truncated"], "head");
    assert_eq!(manifest["omitted"][0], "observer: absent");
    assert_eq!(manifest["facts"]["stage"], "connected");
    let oversized = serde_json::json!({"log": "x".repeat(300 * 1024)});
    assert!(sink.write_manifest(oversized).is_err());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(sink.directory().join("manifest.json")).unwrap()
        )
        .unwrap()["facts"]["stage"],
        "connected",
        "a refused manifest leaves the previous one whole"
    );
}

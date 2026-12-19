use super::*;

fn fixture_source(head: char, content: char) -> Source {
    Source {
        checkout: Checkout {
            head: head.to_string().repeat(40),
            fingerprint: content.to_string().repeat(64),
            dirty: true,
        },
        repositories: Vec::new(),
    }
}

fn line(event: &str, phase: char, source: Option<Source>) -> String {
    format!(
        "SEEDDESK_FOCUSED_SOURCE {}\n",
        serde_json::json!({
            "schema": 1, "event": event, "phase": phase.to_string().repeat(32), "command": "check", "source": source,
        })
    )
}

#[test]
fn changed_and_mixed_sources_survive_split_streams_noise_and_duplicate_remote_receipts() {
    let mut output = crate::gate::BuildOutput::default();
    let request = request_line(&Some(fixture_source('a', 'a')));
    for chunk in request.as_bytes().chunks(7) {
        output.retain(0, chunk);
    }
    let first = line("start", 'a', Some(fixture_source('b', 'b')));
    for chunk in first.as_bytes().chunks(11) {
        output.retain(1, chunk);
        output.retain(0, b"ordinary stdout\n");
    }
    output.retain(
        1,
        line("end", 'a', Some(fixture_source('b', 'b'))).as_bytes(),
    );
    output.retain(1, first.as_bytes());
    let report = output.source_receipts.report();
    assert_eq!(report["source_changed"], true);
    assert_eq!(report["mixed_source"], false);
    assert_eq!(report["phases"].as_array().unwrap().len(), 2);
    output.retain(
        0,
        line("start", 'b', Some(fixture_source('b', 'c'))).as_bytes(),
    );
    output.retain(
        0,
        line("end", 'b', Some(fixture_source('b', 'd'))).as_bytes(),
    );
    output.retain(0, "ordinary output\n".repeat(10_000).as_bytes());
    let report = output.source_receipts.report();
    assert_eq!(report["mixed_source"], true);
    assert_eq!(report["unavailable"], false);
    assert_eq!(report["incomplete"], false);
    assert!(output
        .source_receipts
        .summary()
        .contains("mixed_source=true"));
    assert!(
        !String::from_utf8_lossy(&output.tail.iter().copied().collect::<Vec<_>>())
            .contains("SEEDDESK_FOCUSED_SOURCE")
    );
}

#[test]
fn unknown_incomplete_and_truncated_receipts_never_claim_exact_source() {
    let mut receipts = Receipts::default();
    receipts.retain(b" SEEDDESK_FOCUSED_SOURCE {}");
    assert_eq!(receipts.report()["unavailable"], true);
    receipts.retain(request_line(&None).trim_end().as_bytes());
    receipts.retain(line("start", 'a', None).trim_end().as_bytes());
    assert_eq!(receipts.report()["unavailable"], true);
    assert_eq!(receipts.report()["incomplete"], true);
    for number in 0..40 {
        let record = serde_json::json!({ "schema": 1, "event": "start", "phase": format!("{number:032x}"),
            "command": "test", "source": fixture_source('b', 'b') });
        receipts.retain(format!("SEEDDESK_FOCUSED_SOURCE {record}").as_bytes());
    }
    assert_eq!(receipts.report()["truncated"], true);
    assert!(serde_json::to_vec(&receipts.report()).unwrap().len() < 20 * 1024);
}

#[test]
fn python_and_request_reader_hash_the_same_actual_files_without_touching_the_index() {
    let root = tempfile::tempdir().unwrap();
    crate::test_git::commit_files(root.path(), &[("input\n.rs", "revision A")]);
    seeddesk_atomic_file::write(root.path().join("input\n.rs"), b"dirty revision B").unwrap();
    seeddesk_atomic_file::write(root.path().join("untracked"), b"additional input").unwrap();
    std::os::unix::fs::symlink("input\n.rs", root.path().join("link")).unwrap();
    let index = fs::read(root.path().join(".git/index")).unwrap();
    let actual = checkout(&Reader::Clone, root.path()).unwrap();
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    let output = std::process::Command::new("/usr/bin/python3")
        .args(["-B", "-c", "import sys,json; sys.path.insert(0,sys.argv[1]); import focused_source; print(json.dumps(focused_source.checkout(sys.argv[2])))"])
        .arg(scripts).arg(root.path()).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let python: Checkout = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(python, actual);
    assert!(actual.dirty);
    assert_eq!(fs::read(root.path().join(".git/index")).unwrap(), index);
}

mod support;
use seeddesk_printing::{snapshot_document, valid_address, Error};
use std::{
    fs::File,
    io::{Seek, SeekFrom, Write},
    sync::atomic::AtomicBool,
};
#[test]
fn real_ipp_submissions_options_queue_cancel_and_uncertain_reply() {
    let fixture = support::Fixture::new();
    let client = fixture.client();
    let snapshot = client.snapshot().unwrap();
    assert_eq!(snapshot.printers.len(), 1);
    assert_eq!(snapshot.default.as_deref(), Some("Fixture"));
    let printer = client.printer("Fixture").unwrap();
    assert!(printer.valid());
    let mut options = printer.defaults.clone();
    options.copies = 2;
    options.sides = "two-sided-long-edge".into();
    options.color = "color".into();
    let document = b"%PDF-1.4\n% isolated fixture\n%%EOF\n";
    let id = client
        .submit(&printer, &options, document, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(id, 1);
    assert_eq!(
        std::fs::read(fixture.root.join("document-1.pdf")).unwrap(),
        document
    );
    let jobs = client.jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].destination, "Fixture");
    assert!(jobs[0].active);
    assert_eq!(client.cancel("Other", id), Err(Error::Gone));
    client.cancel("Fixture", id).unwrap();
    assert!(!client.jobs().unwrap()[0].active);
    seeddesk_atomic_file::write(fixture.root.join("lose-reply"), b"").unwrap();
    assert_eq!(
        client.submit(&printer, &options, document, &AtomicBool::new(false)),
        Err(Error::Uncertain)
    );
    assert_eq!(client.jobs().unwrap().len(), 2);
    assert_eq!(
        client.jobs().unwrap().len(),
        2,
        "reconnect only queries; it never resubmits"
    );
    assert!(!fixture.root.join("document-3.pdf").exists());
    let saved = std::fs::read_to_string(fixture.root.join("jobs.json")).unwrap();
    assert!(saved.contains("two-sided-long-edge"));
    assert!(saved.contains("color"));
}
#[test]
fn a_cancellation_whose_reply_is_lost_is_confirmed_from_the_queue() {
    // The scheduler cancels the job and its reply never arrives. The job's own
    // record says the cancellation happened, so the caller hears that rather
    // than an uncertainty it would resolve by reading the same record itself.
    let fixture = support::Fixture::new();
    let client = fixture.client();
    let printer = client.printer("Fixture").unwrap();
    let document = b"%PDF-1.4\n%%EOF\n";
    let id = client
        .submit(
            &printer,
            &printer.defaults,
            document,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(client.jobs().unwrap()[0].active);
    seeddesk_atomic_file::write(fixture.root.join("lose-reply"), b"").unwrap();
    client.cancel("Fixture", id).unwrap();
    assert!(!client.jobs().unwrap()[0].active);
    std::fs::remove_file(fixture.root.join("lose-reply")).unwrap();
    // A job that is already gone from the active set cannot be cancelled twice.
    assert_eq!(client.cancel("Fixture", id), Err(Error::Gone));
}
#[test]
fn offline_refusal_formats_authorization_and_service_loss_are_distinct() {
    let fixture = support::Fixture::new();
    let client = fixture.client();
    let p = client.printer("Fixture").unwrap();
    let doc = b"%PDF-1.4\n%%EOF\n";
    for (file, error) in [
        ("refuse", Error::Refused),
        ("unauthorized", Error::Unauthorized),
        ("unsupported", Error::Unsupported),
    ] {
        seeddesk_atomic_file::write(fixture.root.join(file), b"").unwrap();
        assert_eq!(
            client.submit(&p, &p.defaults, doc, &AtomicBool::new(false)),
            Err(error)
        );
        std::fs::remove_file(fixture.root.join(file)).unwrap();
    }
    seeddesk_atomic_file::write(fixture.root.join("offline"), b"").unwrap();
    assert!(client.printer("Fixture").unwrap().state.contains("offline"));
    assert_eq!(
        client.submit(&p, &p.defaults, doc, &AtomicBool::new(true)),
        Err(Error::Cancelled)
    );
    assert!(!fixture.root.join("document-1.pdf").exists());
    let socket = fixture.root.join("cups.sock");
    drop(fixture);
    assert_eq!(
        seeddesk_printing::Client::at(socket, "fixture-user".into()).jobs(),
        Err(Error::Unavailable)
    );
}
#[test]
fn descriptors_are_snapshotted_without_seeking_the_callers_offset() {
    let fixture = support::Fixture::new();
    let path = fixture.root.join("source.pdf");
    let original = b"%PDF-1.4\noriginal\n%%EOF\n";
    seeddesk_atomic_file::write(&path, original).unwrap();
    let mut file = File::open(&path).unwrap();
    file.seek(SeekFrom::Start(8)).unwrap();
    let bytes =
        snapshot_document(&file, &AtomicBool::new(false), &fixture.root.join("cache")).unwrap();
    assert_eq!(file.stream_position().unwrap(), 8);
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt the case changes the snapshotted file in place
    File::create(&path).unwrap().write_all(b"changed").unwrap();
    let mut frozen = vec![0; bytes.len() as usize];
    bytes.read_at(&mut frozen, 0).unwrap();
    assert_eq!(frozen, original);
    assert_eq!(
        std::fs::read_dir(fixture.root.join("cache"))
            .unwrap()
            .count(),
        0
    );
    assert!(snapshot_document(
        &File::open("/dev/zero").unwrap(),
        &AtomicBool::new(false),
        &fixture.root.join("cache")
    )
    .is_err());
    assert!(
        snapshot_document(&file, &AtomicBool::new(false), &fixture.root.join("cache")).is_err()
    );
}
#[test]
fn addresses_refuse_credentials_commands_legacy_transports_and_bad_ports() {
    for address in [
        "ipp://printer.local/ipp/print",
        "ipps://printer.local:631/ipp/print",
        "ipp://[::1]:8000/ipp/print",
    ] {
        assert!(valid_address(address), "{address}");
    }
    for address in [
        "ipp://user:secret@printer/ipp/print",
        "ipp://printer:0/ipp/print",
        "ipp://printer:999999/ipp/print",
        "socket://printer:9100",
        "ipp://printer/../admin",
        "ipp://printer/ipp/print\nrun",
        "ipp://printer/",
    ] {
        assert!(!valid_address(address), "{address}");
    }
}

#[test]
fn an_http_authentication_refusal_is_not_an_uncertain_print() {
    let fixture = support::Fixture::new();
    let client = fixture.client();
    let printer = client.printer("Fixture").unwrap();
    seeddesk_atomic_file::write(fixture.root.join("http-auth"), b"").unwrap();
    assert_eq!(
        client.submit(
            &printer,
            &printer.defaults,
            include_bytes!("document.pdf"),
            &std::sync::atomic::AtomicBool::new(false)
        ),
        Err(seeddesk_printing::Error::Unauthorized)
    );
    assert!(client.jobs().unwrap().is_empty());
}

#[test]
fn local_authentication_identity_cannot_inject_http_headers() {
    let fixture = support::Fixture::new();
    let client = seeddesk_printing::Client::at(
        fixture.root.join("cups.sock"),
        "fixture-user\r\nInjected: value".into(),
    );
    assert_eq!(client.jobs(), Err(Error::Invalid));
    assert!(!fixture.root.join("document-1.pdf").exists());
}

#[test]
fn the_service_preserves_ipp_endpoints_without_inventing_legacy_addresses() {
    let fixture = support::Fixture::new();
    let client = fixture.client();
    let devices = client.devices().unwrap();
    assert_eq!(
        devices,
        vec![
            // "Unknown" is not a make and model, so the service's own name for
            // it is what a person is shown.
            seeddesk_printing::Device {
                model: "Office printer".into(),
                address: "ipps://printer.local:631/ipp/print".into(),
            },
        ],
        "only devices a driverless queue can be added for belong in the list"
    );
    seeddesk_atomic_file::write(fixture.root.join("devices-unauthorized"), b"").unwrap();
    assert_eq!(client.devices(), Err(Error::Unauthorized));
    std::fs::remove_file(fixture.root.join("cups.sock")).unwrap();
    assert_eq!(client.devices(), Err(Error::Unavailable));
}

#[test]
fn a_large_sparse_pdf_is_snapshotted_completely_in_private_storage() {
    use std::os::unix::fs::{FileExt, MetadataExt};
    let fixture = support::Fixture::new();
    let path = fixture.root.join("large.pdf");
    // atomic-write: exempt private source fixture, deliberately sparse
    #[allow(clippy::disallowed_methods)]
    let source = File::create(&path).unwrap();
    let length = 64 * 1024 * 1024 + 19;
    source.set_len(length).unwrap();
    source.write_all_at(b"%PDF-1.4\n", 0).unwrap();
    source.write_all_at(b"%%EOF\n", length - 6).unwrap();
    drop(source);
    let mut source = File::open(&path).unwrap();
    source.seek(SeekFrom::Start(17)).unwrap();
    let cache = fixture.root.join("private-cache");
    let snapshot = snapshot_document(&source, &AtomicBool::new(false), &cache).unwrap();
    assert_eq!(snapshot.len(), length);
    assert_eq!(source.stream_position().unwrap(), 17);
    let mut tail = [0; 6];
    snapshot.read_at(&mut tail, length - 6).unwrap();
    assert_eq!(&tail, b"%%EOF\n");
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
    let storage_failure = snapshot_document(&source, &AtomicBool::new(false), &path).unwrap_err();
    assert_eq!(storage_failure, Error::DocumentStorage);
    assert_eq!(
        snapshot_document(&source, &AtomicBool::new(true), &cache).unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(std::fs::metadata(&path).unwrap().size(), length);
    let client = fixture.client();
    let printer = client.printer("Fixture").unwrap();
    let id = client
        .submit_snapshot(
            &printer,
            &printer.defaults,
            &snapshot,
            &AtomicBool::new(false),
        )
        .unwrap();
    let received = File::open(fixture.root.join(format!("document-{id}.pdf"))).unwrap();
    assert_eq!(received.metadata().unwrap().len(), length);
    let mut wanted = [0; 64 * 1024];
    let mut actual = [0; 64 * 1024];
    let mut offset = 0;
    while offset < length {
        let count = (length - offset).min(wanted.len() as u64) as usize;
        snapshot.read_at(&mut wanted[..count], offset).unwrap();
        received
            .read_exact_at(&mut actual[..count], offset)
            .unwrap();
        assert_eq!(&actual[..count], &wanted[..count]);
        offset += count as u64;
    }
    let generated = seeddesk_printing::DocumentSnapshot::generate(&cache, |sink| {
        sink.write_all(b"%PDF-1.4\n").unwrap();
        Err("injected generation failure".into())
    });
    assert_eq!(generated.unwrap_err(), "injected generation failure");
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
}

#[test]
fn current_jobs_and_exact_mutations_are_independent_of_old_history() {
    let fixture = support::Fixture::new();
    let mut records = (1..=140)
        .map(|id| format!(r#"{{"id":{id},"state":9,"name":"Old document"}}"#))
        .collect::<Vec<_>>();
    records.extend((1000..=1279).map(|id| {
        format!(r#"{{"id":{id},"state":3,"owner":"someone-else","name":"Foreign label"}}"#)
    }));
    // Deliberately reverse the active IDs to exercise scheduler order, not ID order.
    records.extend(
        (141..=280)
            .rev()
            .map(|id| format!(r#"{{"id":{id},"state":3,"name":"Current document"}}"#)),
    );
    seeddesk_atomic_file::write(
        fixture.root.join("seed-jobs.json"),
        format!("[{}]", records.join(",")).as_bytes(),
    )
    .unwrap();
    let client = fixture.client();
    let current = client.current_jobs().unwrap();
    assert_eq!(current.len(), 140);
    assert!(current
        .iter()
        .all(|job| job.active && job.name != "Foreign label"));
    let jobs = client.jobs().unwrap();
    assert_eq!(jobs.len(), 140 + seeddesk_printing::MAX_JOBS);
    assert!(jobs
        .iter()
        .any(|job| job.id == 280 && job.name == "Current document"));
    assert_eq!(client.job("Other", 280), Err(Error::Gone));
    assert_eq!(client.job("Fixture", 139).unwrap().name, "Old document");
    client.cancel("Fixture", 280).unwrap();
    assert!(!client.job("Fixture", 280).unwrap().active);
    assert!(client.job("Fixture", 279).unwrap().active);
}

#[test]
fn named_jobs_and_hold_release_preserve_exact_identity_and_actual_states() {
    let fixture = support::Fixture::new();
    let client = fixture.client();
    let printer = client.printer("Fixture").unwrap();
    let first = client
        .submit_named(
            &printer,
            &printer.defaults,
            "Budget 2027",
            b"%PDF-test",
            &AtomicBool::new(false),
        )
        .unwrap();
    let second = client
        .submit_named(
            &printer,
            &printer.defaults,
            "Trip notes",
            b"%PDF-test",
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(client.job("Fixture", first).unwrap().name, "Budget 2027");
    assert_eq!(client.job("Fixture", second).unwrap().name, "Trip notes");
    let held = client.hold("Fixture", second).unwrap();
    assert!(held.can_release());
    assert!(!held.can_hold());
    assert!(client.job("Fixture", first).unwrap().can_hold());
    assert_eq!(client.hold("Fixture", second), Err(Error::Refused));
    let released = client.release("Fixture", second).unwrap();
    assert!(released.can_hold());
    assert!(!released.can_release());
    seeddesk_atomic_file::write(fixture.root.join("mutation-refused"), b"").unwrap();
    assert_eq!(client.hold("Fixture", first), Err(Error::Refused));
    std::fs::remove_file(fixture.root.join("mutation-refused")).unwrap();
    seeddesk_atomic_file::write(fixture.root.join("lose-reply"), b"").unwrap();
    assert!(client.hold("Fixture", first).unwrap().can_release());
    assert!(client.release("Fixture", first).unwrap().can_hold());
    std::fs::remove_file(fixture.root.join("lose-reply")).unwrap();
    seeddesk_atomic_file::write(fixture.root.join("finish-on-mutation"), b"").unwrap();
    let finished = client.hold("Fixture", first).unwrap();
    assert!(
        !finished.active,
        "a confirmed mutation never fabricates its requested state"
    );
    assert_eq!(client.release("Fixture", first), Err(Error::Gone));
    client.cancel("Fixture", second).unwrap();
}

#[test]
fn exact_lookup_rejects_other_accounts_and_missing_jobs() {
    let fixture = support::Fixture::new();
    seeddesk_atomic_file::write(
        fixture.root.join("seed-jobs.json"),
        br#"[{"id":1,"state":3,"owner":"someone-else"}]"#,
    )
    .unwrap();
    let client = fixture.client();
    assert!(client.jobs().unwrap().is_empty());
    assert_eq!(client.job("Fixture", 1), Err(Error::Gone));
    assert_eq!(client.cancel("Fixture", 1), Err(Error::Gone));
    assert_eq!(client.hold("Fixture", 1), Err(Error::Gone));
    assert_eq!(client.release("Fixture", 1), Err(Error::Gone));
    let identity = seeddesk_printing::JobIdentity {
        destination: "Fixture".into(),
        id: 1,
    };
    let mut tracker = seeddesk_printing::AttentionTracker::default();
    tracker.track(identity.clone()).unwrap();
    let update = tracker
        .observe(&identity, client.job("Fixture", 1))
        .unwrap();
    assert_eq!(update.retired, Some(seeddesk_printing::Retirement::Gone));
    assert!(
        tracker.is_idle(),
        "a confirmed foreign record causes no ongoing own-job polling"
    );
    assert_eq!(client.job("Fixture", 2), Err(Error::Gone));
}

#[test]
fn snapshot_submission_carries_a_bounded_title_without_changing_document_bytes() {
    let fixture = support::Fixture::new();
    let client = fixture.client();
    let printer = client.printer("Fixture").unwrap();
    let title = "ä".repeat(200);
    let snapshot =
        seeddesk_printing::DocumentSnapshot::generate(&fixture.root.join("cache"), |out| {
            out.write_all(b"%PDF-fixture").map_err(|e| e.to_string())
        })
        .unwrap()
        .with_title(&title);
    let id = client
        .submit_snapshot(
            &printer,
            &printer.defaults,
            &snapshot,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(client.job("Fixture", id).unwrap().name, "ä".repeat(127));
    assert_eq!(
        std::fs::read(fixture.root.join(format!("document-{id}.pdf"))).unwrap(),
        b"%PDF-fixture"
    );
    assert_eq!(seeddesk_printing::job_name("\n\t"), "Application document");
    assert_eq!(seeddesk_printing::job_name("  Trip\nnotes  "), "Tripnotes");
    let collated = snapshot.with_collation(Some(true));
    client
        .submit_snapshot(
            &printer,
            &printer.defaults,
            &collated,
            &AtomicBool::new(false),
        )
        .unwrap();
    let saved = std::fs::read_to_string(fixture.root.join("jobs.json")).unwrap();
    assert!(saved.contains("separate-documents-collated-copies"));
    let uncollated = collated.with_collation(Some(false));
    client
        .submit_snapshot(
            &printer,
            &printer.defaults,
            &uncollated,
            &AtomicBool::new(false),
        )
        .unwrap();
    let saved = std::fs::read_to_string(fixture.root.join("jobs.json")).unwrap();
    assert!(saved.contains("separate-documents-uncollated-copies"));
}

#[test]
fn a_scheduler_ignoring_the_cursor_cannot_spin_or_claim_a_complete_current_list() {
    let fixture = support::Fixture::new();
    let records = (1..=128)
        .map(|id| format!(r#"{{"id":{id},"state":3}}"#))
        .collect::<Vec<_>>();
    seeddesk_atomic_file::write(
        fixture.root.join("seed-jobs.json"),
        format!("[{}]", records.join(",")).as_bytes(),
    )
    .unwrap();
    seeddesk_atomic_file::write(fixture.root.join("ignore-cursor"), b"").unwrap();
    assert_eq!(fixture.client().current_jobs(), Err(Error::Invalid));
}

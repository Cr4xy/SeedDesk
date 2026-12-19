use super::*;

#[test]
fn bounded_collection_publishes_private_reports_with_the_existing_fields() {
    let root = tempfile::tempdir().unwrap();
    let owner = rustix::process::geteuid().as_raw();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    struct Fixture(Vec<&'static str>);
    impl Collector for Fixture {
        fn collect(&mut self, source: Source) -> Capture {
            self.0.push(source.name());
            match source {
                Source::Unit => Capture {
                    bytes: b"Result=failed\nExecMainCode=1\nExecMainStatus=6\nInvocationID=fixed\n"
                        .to_vec(),
                    ..Capture::default()
                },
                Source::Journal => Capture {
                    bytes: vec![b'j'; BYTE_LIMIT * 2],
                    ..Capture::default()
                },
                Source::Coredump => Capture {
                    bytes: b"partial diagnostic".to_vec(),
                    timed_out: true,
                    ..Capture::default()
                },
                _ => Capture {
                    bytes: b"fixed system source".to_vec(),
                    ..Capture::default()
                },
            }
        }
    }
    let mut fixture = Fixture(Vec::new());
    let report = publish(root.path(), owner, &mut fixture).unwrap();
    assert_eq!(report.parent(), Some(root.path()));
    assert!(report
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("manual-"));
    assert_eq!(report.metadata().unwrap().mode() & 0o777, 0o700);
    assert_eq!(fixture.0.len(), 7);
    for entry in fs::read_dir(&report).unwrap() {
        let info = entry.unwrap().metadata().unwrap();
        assert!(info.is_file());
        assert_eq!(info.uid(), owner);
        assert_eq!(info.mode() & 0o777, 0o600);
        assert!(info.len() <= (BYTE_LIMIT + 65536 + 128) as u64);
    }
    let collection: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("collection.json")).unwrap()).unwrap();
    assert_eq!(collection["journal.txt"]["truncated"], true);
    assert_eq!(collection["coredump.txt"]["timed_out"], true);
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(report.join("summary.json")).unwrap()).unwrap();
    assert_eq!(summary.as_object().unwrap().len(), 7);
    assert_eq!(summary["service_result"], "failed");
    assert_eq!(summary["invocation_id"], "fixed");
    let alias = root.path().join("untrusted-parent");
    std::os::unix::fs::symlink(root.path(), &alias).unwrap();
    assert!(publish(&alias, owner, &mut fixture).is_err());
}

#[test]
fn sources_are_fixed_system_tools_and_kernel_records_only() {
    assert_eq!(REPORTS, "/var/lib/seeddesk/crash-reports");
    assert!(TIME_LIMIT <= Duration::from_secs(30));
    for source in [
        Source::Unit,
        Source::Journal,
        Source::Coredump,
        Source::Sessions,
    ] {
        let (path, _) = source.command().unwrap();
        assert!(Path::new(path).starts_with("/usr/bin"));
        assert_eq!(source.path(), None);
    }
    assert_eq!(Source::ActiveVt.path(), Some("/sys/class/tty/tty0/active"));
    assert_eq!(Source::Boot.path(), Some("/proc/sys/kernel/random/boot_id"));
    assert_eq!(Source::DeviceHolders.path(), None);
    assert_eq!(Source::DeviceHolders.command(), None);
    let mut data = Vec::new();
    let (ended, truncated) = drain(&mut io::Cursor::new(b"bounded source"), &mut data, 4).unwrap();
    assert!(!ended && truncated);
    assert_eq!(data, b"boun");
    let mut data = Vec::new();
    assert_eq!(
        drain(&mut io::Cursor::new(b"okay"), &mut data, 4).unwrap(),
        (true, false)
    );
}

#[test]
fn collection_ends_at_the_manual_deadline_or_byte_bound_and_keeps_partial_output() {
    let result = collect_pipes(
        &mut io::Cursor::new(b"partial"),
        &mut io::Cursor::new(b""),
        64,
        || Ok(None),
        |out_end, err_end| {
            assert!(out_end && err_end);
            Ok(false)
        },
    )
    .unwrap();
    assert!(result.timed_out);
    assert_eq!(result.bytes, b"partial");
    let result = collect_pipes(
        &mut io::Cursor::new(b"too much output"),
        &mut io::Cursor::new(b""),
        4,
        || Ok(None),
        |_, _| panic!("the byte bound must stop the child before another wait"),
    )
    .unwrap();
    assert!(result.truncated);
    assert_eq!(result.bytes, b"too ");
    let result = collect_pipes(
        &mut io::Cursor::new(b"finished"),
        &mut io::Cursor::new(b""),
        64,
        || Ok(Some(true)),
        |_, _| panic!("a finished child needs no wait"),
    )
    .unwrap();
    assert!(!result.timed_out && !result.failed);
}

#[test]
fn holders_read_kernel_links_without_opening_their_targets() {
    let proc_root = tempfile::tempdir().unwrap();
    let fds = proc_root.path().join("42/fd");
    fs::create_dir_all(&fds).unwrap();
    for (name, target) in [
        ("1", "/dev/dri/card123"),
        ("2", "/dev/input/event9"),
        ("3", "/dev/tty9"),
        ("4", "/dev/dri/card123"),
        ("5", "/stalled/fuse/file"),
        ("6", "/dev/dri/cardbad"),
        ("7", "/dev/input/event1 (deleted)"),
    ] {
        std::os::unix::fs::symlink(target, fds.join(name)).unwrap();
    }
    let capture = holders_at(proc_root.path(), || false).unwrap();
    let entries: serde_json::Value = serde_json::from_slice(&capture.bytes).unwrap();
    assert_eq!(
        entries,
        serde_json::json!([
            {"pid":42,"device":"/dev/dri/card123"},
            {"pid":42,"device":"/dev/input/event9"},
            {"pid":42,"device":"/dev/tty9"}
        ])
    );
    assert!(!capture.truncated && !capture.timed_out && !capture.failed);
    let capture = holders_at(proc_root.path(), || true).unwrap();
    assert!(capture.truncated && capture.timed_out);
    assert_eq!(capture.bytes, b"[]");
}

#[test]
fn exited_process_marks_holders_incomplete_and_does_not_discard_live_holders() {
    let proc_root = tempfile::tempdir().unwrap();
    fs::create_dir(proc_root.path().join("1")).unwrap();
    fs::create_dir_all(proc_root.path().join("2/fd")).unwrap();
    std::os::unix::fs::symlink("/dev/tty9", proc_root.path().join("2/fd/0")).unwrap();
    let capture = holders_at(proc_root.path(), || false).unwrap();
    assert!(capture.truncated);
    assert!(!capture.failed && !capture.timed_out);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&capture.bytes).unwrap(),
        serde_json::json!([{"pid":2,"device":"/dev/tty9"}])
    );
}

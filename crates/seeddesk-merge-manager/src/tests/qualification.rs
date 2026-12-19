use super::*;

#[track_caller]
fn repair_record(before: &str, after: &str) -> RepairRecord {
    RepairRecord {
        model: RepairModel::LegacyUnspecified,
        resulting_oid: Some(after.to_owned()),
        status: RepairStatus::Approved,
        ..test_repair_record(&format!("repair-{after}"), before, RepairModel::CodexSol)
    }
}

#[track_caller]
fn fixture() -> (TempDir, Shared, String, String, String) {
    let builder = TestManagerFixture::builder();
    let chat = builder.commit("src/notepad.rs", "// chat\n", "chat");
    let repaired = builder.commit("src/notepad.rs", "// repair\n", "repair");
    let fixture = builder
        .scratch_at(&repaired)
        .integration_oid(Some(repaired.clone()))
        .build();
    (
        fixture.repository,
        fixture.shared,
        fixture.base_oid,
        chat,
        repaired,
    )
}

#[test]
fn integration_without_manager_repairs_declares_an_explicit_empty_qualification_scope() {
    let (_repository, shared, base, _chat, repaired) = fixture();
    let scope = qualification_repairs(&shared, &base).unwrap();
    let document = serde_json::to_value(scope).unwrap();
    assert_eq!(document["base"], base);
    assert_eq!(document["head"], repaired);
    assert_eq!(document["repairs"], serde_json::json!([]));
}

#[test]
fn archived_repairs_remain_qualification_inputs_after_restart_and_new_proposals() {
    let (repository, shared, base, chat, repaired) = fixture();
    let record = repair_record(&chat, &repaired);
    let mut records = vec![record.clone(); MAX_REPAIR_RECORDS];
    make_repair_room(&shared.paths.archive_path, &mut records, None).unwrap();
    // Only the archive carries the repair when the reconstructed manager reads
    // it. Its bounded live history has already moved on to other operations.
    let imported = commit_path(
        &shared.paths.scratch_worktree,
        "src/notepad.rs",
        "// later proposal\n",
        "later proposal",
    );
    let scope = qualification_repairs(&shared, &base).unwrap();
    assert_eq!(
        scope.repairs,
        vec![QualificationRepair {
            before: vec![chat],
            after: repaired.clone(),
        }]
    );
    assert_eq!(serde_json::to_value(scope).unwrap()["head"], imported);
    // Once canonical includes the repair it is no longer this batch's work.
    assert!(qualification_repairs(&shared, &repaired)
        .unwrap()
        .repairs
        .is_empty());
    assert!(repository.path().is_dir());
}

#[test]
fn qualification_keeps_every_approved_repair_but_ignores_rejected_and_abandoned_work() {
    let (repository, shared, base, chat, first) = fixture();
    let second = commit_path(
        &shared.paths.scratch_worktree,
        "src/notepad.rs",
        "// second repair\n",
        "repair",
    );
    let abandoned = commit_path(
        repository.path(),
        "src/notepad.rs",
        "// abandoned\n",
        "abandoned",
    );
    let mut rejected = repair_record(&first, &second);
    rejected.status = RepairStatus::Rejected;
    shared.lock_state().unwrap().persistent.repairs = vec![
        repair_record(&chat, &first),
        repair_record(&first, &second),
        repair_record(&first, &abandoned),
        rejected,
    ];
    let scope = qualification_repairs(&shared, &base).unwrap();
    assert_eq!(scope.repairs.len(), 2);
    assert!(scope.repairs.contains(&QualificationRepair {
        before: vec![chat],
        after: first.clone()
    }));
    assert!(scope.repairs.contains(&QualificationRepair {
        before: vec![first],
        after: second
    }));
}

#[test]
fn conflict_qualification_carries_both_inputs_and_deduplicates_archived_records() {
    let (_repository, shared, base, chat, repaired) = fixture();
    let mut record = repair_record(&chat, &repaired);
    record.operation = GitOperationKind::MergeCanonical;
    record.target_oid = base.clone();
    append_archive(
        &shared.paths.archive_path,
        &ArchiveRecord::Repair {
            archived_unix_ms: 1,
            repair: &record,
        },
    )
    .unwrap();
    shared.lock_state().unwrap().persistent.repairs.push(record);
    let scope = qualification_repairs(&shared, &base).unwrap();
    assert_eq!(
        scope.repairs,
        vec![QualificationRepair {
            before: vec![chat, base],
            after: repaired
        }]
    );
}

#[test]
fn a_partial_archive_cannot_silently_drop_a_repairs_qualification() {
    let (_repository, shared, base, _chat, _repaired) = fixture();
    seeddesk_atomic_file::write(&shared.paths.archive_path, b"{\"record\":\"repair\"").unwrap();
    assert!(qualification_repairs(&shared, &base)
        .unwrap_err()
        .to_string()
        .contains("incomplete"));
}

#[test]
fn long_histories_keep_live_and_archived_qualification_beyond_diagnostic_output() {
    let (_repository, shared, base, chat, archived) = fixture();
    let marks = shared.paths.state_directory.join("qualification-marks");
    let mut input = String::new();
    for mark in 1..=450 {
        input.push_str(&format!(
            "commit refs/heads/qualification-chain\nmark :{mark}\ncommitter Test <test@example.invalid> 1 +0000\ndata 6\nlater\n"
        ));
        if mark == 1 {
            input.push_str(&format!("from {archived}\n"));
        }
        input.push('\n');
    }
    let mut command = sanitized_git_command();
    command
        .current_dir(&shared.paths.scratch_worktree)
        .args(["fast-import", "--quiet"])
        .arg(format!("--export-marks={}", marks.display()));
    let output = run_bounded_command_with_input(
        &mut command,
        Some(input.into_bytes()),
        GIT_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        "create long qualification history",
    )
    .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let marks = fs::read_to_string(marks).unwrap();
    let live = marks
        .lines()
        .find_map(|line| line.strip_prefix(":1 "))
        .unwrap();
    git_success(
        &shared.paths.scratch_worktree,
        ["reset", "--hard", "refs/heads/qualification-chain"],
        "select long history",
    )
    .unwrap();
    append_archive(
        &shared.paths.archive_path,
        &ArchiveRecord::Repair {
            archived_unix_ms: 1,
            repair: &repair_record(&chat, &archived),
        },
    )
    .unwrap();
    shared.lock_state().unwrap().persistent.repairs = vec![repair_record(&archived, live)];
    let scope = qualification_repairs(&shared, &base).unwrap();
    assert_eq!(scope.repairs.len(), 2);
    assert!(scope.repairs.contains(&QualificationRepair {
        before: vec![chat],
        after: archived.clone(),
    }));
    assert!(scope.repairs.contains(&QualificationRepair {
        before: vec![archived],
        after: live.to_owned(),
    }));
}

#[test]
fn ancestry_parser_requires_complete_exact_oids_across_fragmented_reads() {
    struct Fragmented<'a>(&'a [u8]);
    impl Read for Fragmented<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = buffer.len().min(self.0.len()).min(3);
            buffer[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }
    for length in [40, 64] {
        let oid = "a".repeat(length);
        let candidates = HashSet::from([oid.clone()]);
        let valid = format!("{}\n{oid}\n", "b".repeat(length));
        assert_eq!(
            read_git_candidate_oids(Fragmented(valid.as_bytes()), length, &candidates).unwrap(),
            candidates
        );
        for invalid in [
            oid.clone(),
            format!("{oid}a\n"),
            format!("{}\n", "A".repeat(length)),
        ] {
            let output = format!("{oid}\n{invalid}");
            assert!(
                read_git_candidate_oids(Fragmented(output.as_bytes()), length, &candidates)
                    .is_err()
            );
        }
    }
}

#[test]
fn unsuccessful_ancestry_command_never_returns_its_valid_prefix() {
    let (_repository, shared, _base, _chat, head) = fixture();
    let mut command = Command::new("/bin/sh");
    configure_parent_death(&mut command);
    command.args(["-c", "printf '%s\\n' \"$1\"; exit 7", "ancestry", &head]);
    assert!(run_git_candidate_stream(
        &shared,
        &mut command,
        head.len(),
        HashSet::from([head.clone()])
    )
    .unwrap_err()
    .to_string()
    .contains("failed"));
}

#[test]
fn conflicting_qualification_inputs_only_refuse_repairs_in_the_range() {
    let (_repository, shared, base, chat, head) = fixture();
    let mut conflict = repair_record(&chat, &head);
    conflict.before_oid = base.clone();
    shared.lock_state().unwrap().persistent.repairs = vec![repair_record(&chat, &head), conflict];
    assert!(qualification_repairs(&shared, &base)
        .unwrap_err()
        .to_string()
        .contains("disagree"));
    assert!(qualification_repairs(&shared, &head)
        .unwrap()
        .repairs
        .is_empty());
}

#[test]
fn ancestry_read_failure_never_returns_a_valid_prefix() {
    struct FailsAfterPrefix(std::io::Cursor<Vec<u8>>);
    impl Read for FailsAfterPrefix {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.0.read(buffer)?;
            if count == 0 {
                Err(io::Error::other("injected ancestry read failure"))
            } else {
                Ok(count)
            }
        }
    }
    let oid = "a".repeat(40);
    assert!(read_git_candidate_oids(
        FailsAfterPrefix(std::io::Cursor::new(format!("{oid}\n").into_bytes())),
        40,
        &HashSet::from([oid])
    )
    .is_err());
}

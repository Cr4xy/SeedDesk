use super::*;
use seeddesk_core::canonical_build::{
    CanonicalBuildAcceptance, CANONICAL_BUILD_RECEIPT_NAME, CANONICAL_BUILD_STORE_RELATIVE,
};

#[cfg(feature = "harness-clock")]
#[test]
fn fixture_capacity_is_read_only_for_an_explicit_headless_gate() {
    assert_eq!(
        harness_storage_free_bytes(false, Some(OsStr::new("invalid"))).unwrap(),
        None
    );
    assert_eq!(harness_storage_free_bytes(true, None).unwrap(), None);
    for invalid in ["", "-1", "+1", " 1", "1 ", "18446744073709551616"] {
        assert_eq!(
            harness_storage_free_bytes(true, Some(OsStr::new(invalid)))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput,
            "{invalid:?} must not fabricate capacity or fall back to the host"
        );
    }
}

#[cfg(feature = "harness-clock")]
#[test]
fn fixture_capacity_uses_the_unchanged_storage_admission_policy() {
    let temporary = TempDir::new().unwrap();
    let needed = seeddesk_workflow::gate_checkpoint::HOST_BOOKKEEPING_BYTES;
    for free in [0, needed - 1, needed] {
        let supplied = free.to_string();
        let observed = harness_storage_free_bytes(true, Some(OsStr::new(&supplied)))
            .unwrap()
            .unwrap();
        assert_eq!(observed, free);
        let result = seeddesk_workflow::gate_checkpoint::check_host_storage_with(
            &[temporary.path()],
            |_| Ok(observed),
        );
        if free < needed {
            let error = result.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::StorageFull);
            assert!(error.to_string().contains(&format!("{free} bytes free")));
        } else {
            result.unwrap();
        }
    }
}

fn retention_fixture() -> (TempDir, String, PathBuf, PathBuf) {
    let (repository, head) = initialize_repository();
    let paths = resolve_paths(
        Some(repository.path()),
        Some(&repository.path().join(".git/retention-state")),
        None,
    )
    .unwrap();
    let release = repository.path().join("target/release");
    write_test_complete_release(repository.path());
    (repository, head, paths.git_common_directory, release)
}

// Exercise the CLI's pure postcondition over the real store's result, without
// changing the process-wide environment or its cached build identity.
fn kept_files(directory: &Path) -> Vec<(OsString, u64, u32, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            (
                entry.file_name(),
                metadata.ino(),
                metadata.mode(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

#[test]
fn ungated_retention_accepts_and_describes_an_existing_gate_without_replacing_it() {
    let (_repository, head, git_common, release) = retention_fixture();
    let accepted =
        retain_canonical_build(&git_common, &release, &head, &GateScope::Mutator).unwrap();
    let kept = git_common.join(CANONICAL_BUILD_STORE_RELATIVE).join(&head);
    let before = kept_files(&kept);
    assert!(before
        .iter()
        .any(|(name, _, _, _)| name == CANONICAL_BUILD_RECEIPT_NAME));
    drop(accepted);

    seeddesk_atomic_file::write(release.join("seeddesk-desktop"), "fresh unaccepted output")
        .unwrap();
    let retained = retain_ungated_canonical_build(&git_common, &release, &head).unwrap();
    let message = retained_canonical_build_message(&retained, &head, true).unwrap();
    assert_eq!(
        message,
        format!(
            "The accepted complete runtime for {head} is already kept. This build does not replace it."
        )
    );
    assert_eq!(retained.head_oid(), head);
    assert_eq!(retained.runtime_head_oid(), head);
    assert_eq!(retained.gated_scope(), Some(&GateScope::Mutator));
    assert_eq!(
        kept_files(&kept),
        before,
        "receipt and every artifact stay unchanged"
    );
    drop(retained);

    let reopened = CanonicalBuildProof::open(&git_common, &head)
        .unwrap()
        .unwrap();
    assert_eq!(reopened.gated_scope(), Some(&GateScope::Mutator));
    assert_eq!(kept_files(&kept), before);
}

#[test]
fn built_retention_is_truthful_and_cannot_satisfy_a_gated_caller_until_upgraded() {
    let (_repository, head, git_common, release) = retention_fixture();
    let built = retain_ungated_canonical_build(&git_common, &release, &head).unwrap();
    assert_eq!(built.acceptance(), &CanonicalBuildAcceptance::Built);
    assert_eq!(
        retained_canonical_build_message(&built, &head, true).unwrap(),
        format!(
            "Kept the complete runtime built for {head}. No gate accepted it, and nothing that requires an accepted build will use it."
        )
    );
    let error = retained_canonical_build_message(&built, &head, false).unwrap_err();
    assert!(error.to_string().contains("not accepted by a gate"));
    assert_eq!(built.acceptance(), &CanonicalBuildAcceptance::Built);
    drop(built);

    seeddesk_atomic_file::write(release.join("seeddesk-desktop"), "newly accepted output").unwrap();
    let gated = retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap();
    assert_eq!(gated.gated_scope(), Some(&GateScope::Full));
    assert_eq!(
        retained_canonical_build_message(&gated, &head, false).unwrap(),
        format!("Retained complete canonical build proof for {head}")
    );
    let desktop = gated
        .artifact_paths()
        .unwrap()
        .into_iter()
        .find(|(name, _)| name == "seeddesk-desktop")
        .unwrap()
        .1;
    assert_eq!(fs::read(desktop).unwrap(), b"newly accepted output");
}

#[test]
fn retention_postcondition_rejects_a_different_revision_for_both_callers() {
    let (_repository, head, git_common, release) = retention_fixture();
    let proof = retain_canonical_build(&git_common, &release, &head, &GateScope::Full).unwrap();
    let other_head = "f".repeat(40);
    assert_ne!(other_head, head);
    for ungated in [false, true] {
        let error = retained_canonical_build_message(&proof, &other_head, ungated).unwrap_err();
        assert!(error.to_string().contains("named the wrong commit"));
    }
}

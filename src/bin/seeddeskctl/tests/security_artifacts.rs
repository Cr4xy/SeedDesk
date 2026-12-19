use super::support::{make_fifo, test_identity};
use crate::artifacts::filesystem::copy_executable_with_mode_and_limit;
use crate::artifacts::probe::{
    current_account_identity, current_artifact_probe_context, inferred_artifact_project_root,
    ArtifactProbeSandbox,
};
use crate::generation::canonical::read_canonical_generation_ref;
use crate::locking::{try_lock_file, LAUNCH_LOCK_AWAITED};
use seeddesk::desktop_protocol::MAX_GENERATION_ARTIFACT_BYTES;
use seeddesk::lock_diagnostics::{
    publish_lock_context, read_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode,
    LockProvenance,
};
use std::fs;
use std::fs::File;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
#[test]
fn launcher_lock_rejects_a_racing_holder() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("path with spaces.lock");
    let purpose = CrossProcessLockPurpose::LauncherLaunch;
    let first = try_lock_file(&path, purpose).unwrap();
    assert!(try_lock_file(&path, purpose).is_err());
    // Parallel tests may fork children that inherit a copy of this fd until `exec`. Dropping
    // `first` ends the lock across all duplicated descriptors so the next owner acquires it
    // immediately.
    drop(first);
    assert!(try_lock_file(&path, purpose).is_ok());
}

/// Verifies `requester` waits for a `CanonicalBundleInspect` lock (taken every 5s by the Mutator's
/// reload probe) rather than refusing. Releases the inspection only after `requester` announces its
/// wait; ending earlier indicates refusal.
fn waits_out_a_canonical_bundle_inspection(requester: CrossProcessLockPurpose) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    let inspection = try_lock_file(&path, CrossProcessLockPurpose::CanonicalBundleInspect).unwrap();
    // Subscribed before the requester starts, so its announcement is seen.
    let woken = LAUNCH_LOCK_AWAITED.subscribe().unwrap();
    let (answer, answered) = std::sync::mpsc::channel();
    let requester_path = path.clone();
    let requester_woken = std::sync::Arc::clone(&woken);
    let requesting = std::thread::spawn(move || {
        let outcome = try_lock_file(&requester_path, requester)
            .map(|held| read_lock_context(held.file()).unwrap().unwrap().purpose)
            .map_err(|error| format!("{error:#}"));
        answer.send(outcome).unwrap();
        requester_woken.wake().unwrap();
    });
    assert!(seeddesk_wait::ready(
        &*woken,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Forever
    )
    .unwrap());
    if let Ok(early) = answered.try_recv() {
        panic!(
            "{} ended while a canonical-bundle inspection held the lock instead of waiting for it: {early:?}",
            requester.as_str()
        );
    }
    drop(inspection);
    assert_eq!(answered.recv().unwrap(), Ok(requester));
    requesting.join().unwrap();
}

#[test]
fn staging_waits_for_a_canonical_bundle_inspection_to_let_the_lock_go() {
    waits_out_a_canonical_bundle_inspection(CrossProcessLockPurpose::CanonicalBuild);
}

#[test]
fn try_publication_waits_for_a_canonical_bundle_inspection_to_let_the_lock_go() {
    waits_out_a_canonical_bundle_inspection(CrossProcessLockPurpose::PreviewGenerationPublish);
}

#[test]
fn staging_and_try_refuse_every_other_holder_at_once_in_the_same_words() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    for holder in [
        CrossProcessLockPurpose::CanonicalBuild,
        CrossProcessLockPurpose::CanonicalBundlePromote,
        CrossProcessLockPurpose::PreviewGenerationPublish,
        CrossProcessLockPurpose::LauncherLaunch,
        CrossProcessLockPurpose::LauncherSessionStart,
        CrossProcessLockPurpose::LauncherStop,
        CrossProcessLockPurpose::LauncherCleanup,
        CrossProcessLockPurpose::LauncherUninstall,
    ] {
        let held = try_lock_file(&path, holder).unwrap();
        let published = read_lock_context(held.file()).unwrap().unwrap();
        for requester in [
            CrossProcessLockPurpose::CanonicalBuild,
            CrossProcessLockPurpose::PreviewGenerationPublish,
        ] {
            let error = format!("{:#}", try_lock_file(&path, requester).err().unwrap());
            assert_eq!(
                error,
                format!(
                    "the SeedDesk launch-operation lock {} is held; published acquisition: {}",
                    path.display(),
                    published.describe()
                ),
                "{} meeting {}",
                requester.as_str(),
                holder.as_str()
            );
        }
        drop(held);
    }
}

#[test]
fn staging_and_try_refuse_a_holder_without_a_known_short_record_at_once() {
    let directory = tempfile::tempdir().unwrap();
    for (name, record, unlisted) in [
        ("empty.lock", &b""[..], false),
        ("undecodable.lock", &b"not an acquisition record"[..], false),
        ("unlisted.lock", &b""[..], true),
    ] {
        let path = directory.path().join(name);
        seeddesk_atomic_file::write(&path, record).unwrap();
        let file = File::options().read(true).write(true).open(&path).unwrap();
        let held = HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::TestJobRunLease,
        )
        .unwrap()
        .unwrap();
        let detail = if unlisted {
            publish_lock_context(
                held.file(),
                CrossProcessLockPurpose::TestJobRunLease,
                LockMode::Exclusive,
                LockProvenance::ExclusiveAcquisition,
            )
            .unwrap();
            format!(
                "published acquisition: {}",
                read_lock_context(held.file()).unwrap().unwrap().describe()
            )
        } else {
            "published acquisition context is unavailable".to_owned()
        };
        for requester in [
            CrossProcessLockPurpose::CanonicalBuild,
            CrossProcessLockPurpose::PreviewGenerationPublish,
        ] {
            let error = format!("{:#}", try_lock_file(&path, requester).err().unwrap());
            assert_eq!(
                error,
                format!(
                    "the SeedDesk launch-operation lock {} is held; {detail}",
                    path.display()
                ),
                "{} meeting {name}",
                requester.as_str()
            );
        }
        drop(held);
    }
}

#[test]
fn other_operations_still_refuse_a_canonical_bundle_inspection_at_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    let inspection = try_lock_file(&path, CrossProcessLockPurpose::CanonicalBundleInspect).unwrap();
    for requester in [
        CrossProcessLockPurpose::CanonicalBundleInspect,
        CrossProcessLockPurpose::CanonicalBundlePromote,
        CrossProcessLockPurpose::LauncherLaunch,
        CrossProcessLockPurpose::LauncherStop,
        CrossProcessLockPurpose::LauncherCleanup,
    ] {
        let error = format!("{:#}", try_lock_file(&path, requester).err().unwrap());
        assert!(
            error.starts_with(&format!(
                "the SeedDesk launch-operation lock {} is held; published acquisition: purpose=canonical_bundle_inspect ",
                path.display()
            )),
            "{}: {error}",
            requester.as_str()
        );
    }
    drop(inspection);
}

#[test]
fn launcher_creates_an_absent_lock_private_to_its_account() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    let held = try_lock_file(&path, CrossProcessLockPurpose::LauncherLaunch).unwrap();
    let metadata = held.file().metadata().unwrap();
    assert_eq!(metadata.mode() & 0o7777, 0o600);
    assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
    assert_eq!(fs::metadata(&path).unwrap().ino(), metadata.ino());
}

#[test]
fn launcher_refuses_another_accounts_lock_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("operation.lock");
    seeddesk_atomic_file::write(&path, b"forged acquisition").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    let before = fs::metadata(&path).unwrap();
    // The test's file belongs to neither root nor the account named here.
    let account = unsafe { libc::geteuid() }.wrapping_add(1);
    let error =
        crate::locking::try_lock_file_as(&path, CrossProcessLockPurpose::LauncherLaunch, account)
            .err()
            .unwrap()
            .to_string();
    assert!(error.contains("belongs to another account"), "{error}");
    let after = fs::metadata(&path).unwrap();
    assert_eq!(
        (after.ino(), after.uid(), after.mode()),
        (before.ino(), before.uid(), before.mode())
    );
    assert_eq!(fs::read(&path).unwrap(), b"forged acquisition");
}

#[test]
fn untrusted_fifo_and_symlink_inputs_are_rejected_without_blocking() {
    let directory = tempfile::tempdir().unwrap();
    let fifo = directory.path().join("fifo");
    make_fifo(&fifo);
    assert!(try_lock_file(&fifo, CrossProcessLockPurpose::LauncherLaunch).is_err());
    assert!(read_canonical_generation_ref(&fifo).is_err());
    assert!(copy_executable_with_mode_and_limit(
        &fifo,
        &directory.path().join("copy"),
        0o700,
        Some(1024),
    )
    .is_err());

    let regular = directory.path().join("regular");
    seeddesk_atomic_file::write(&regular, b"lock").unwrap();
    let link = directory.path().join("link");
    std::os::unix::fs::symlink(&regular, &link).unwrap();
    assert!(try_lock_file(&link, CrossProcessLockPurpose::LauncherLaunch).is_err());
    assert!(copy_executable_with_mode_and_limit(
        &link,
        &directory.path().join("linked-copy"),
        0o700,
        Some(1024),
    )
    .is_err());
}

#[test]
fn source_fingerprint_rejects_fifo_and_symlink_paths_without_blocking() {
    let directory = tempfile::tempdir().unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/source-fingerprint.sh");
    let fifo = directory.path().join("fingerprint-fifo");
    make_fifo(&fifo);
    let regular = directory.path().join("regular");
    seeddesk_atomic_file::write(&regular, b"regular\n").unwrap();
    let symlink = directory.path().join("fingerprint-symlink");
    std::os::unix::fs::symlink(&regular, &symlink).unwrap();

    for (index, unsafe_path) in [fifo, symlink].into_iter().enumerate() {
        let list = directory.path().join(format!("paths-{index}"));
        let mut encoded = unsafe_path.as_os_str().as_bytes().to_vec();
        encoded.push(0);
        seeddesk_atomic_file::write(&list, encoded).unwrap();
        let output = directory.path().join(format!("hashes-{index}"));
        let status = Command::new("/bin/sh")
            .arg("-c")
            .arg(". \"$1\"; seeddesk_hash_nul_paths \"$2\" \"$3\"")
            .arg("seeddesk-fingerprint-test")
            .arg(&script)
            .arg(&list)
            .arg(&output)
            .status()
            .unwrap();
        assert!(!status.success(), "unsafe path was fingerprinted");
    }
}

#[test]
fn artifact_probes_use_a_private_network_runtime_tmp_and_device_view() {
    let directory = tempfile::tempdir().unwrap();
    let hidden = directory.path().join("source");
    let nested = hidden.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let sandbox = ArtifactProbeSandbox::new(test_identity(), [hidden.clone(), nested]);
    let command = sandbox.command(Path::new("/frozen/artifact"), "--seeddesk-build-id");
    let arguments = command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for required in [
        "--new-session",
        "--unshare-pid",
        "--unshare-net",
        "--clearenv",
        "/run",
        "/tmp",
        "/dev",
    ] {
        assert!(arguments.iter().any(|argument| argument == required));
    }
    assert_eq!(
        arguments
            .windows(2)
            .filter(|pair| pair[0] == "--tmpfs" && pair[1] == hidden.to_string_lossy())
            .count(),
        1,
        "nested hidden paths should collapse beneath their hidden parent"
    );
    assert_eq!(arguments[arguments.len() - 2], "/frozen/artifact");
    assert_eq!(arguments[arguments.len() - 1], "--seeddesk-build-id");
}

#[test]
fn account_artifact_probe_exposes_read_only_bytes_in_private_scratch_after_masks() {
    let directory = tempfile::tempdir().unwrap();
    let artifact = directory.path().join("runtime/artifact");
    fs::create_dir_all(&artifact).unwrap();
    for hidden in [directory.path(), Path::new("/tmp"), Path::new("/run")] {
        let sandbox = ArtifactProbeSandbox::new(test_identity(), [hidden.to_path_buf()])
            .with_visible_artifacts(artifact.clone());
        let command = sandbox.command(&artifact.join("seeddesk"), "--seeddesk-build-id");
        let arguments = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let read_only_root = arguments
            .windows(3)
            .position(|args| args == ["--ro-bind", "/", "/"])
            .unwrap();
        let scratch = arguments
            .windows(2)
            .position(|args| args == ["--tmpfs", "/tmp"])
            .unwrap();
        let mount = arguments
            .windows(3)
            .position(|args| {
                args == [
                    "--ro-bind",
                    artifact.to_str().unwrap(),
                    "/tmp/seeddesk-checked-artifacts-0",
                ]
            })
            .unwrap();
        assert!(read_only_root < scratch && scratch < mount);
        let masks = arguments
            .windows(2)
            .enumerate()
            .filter_map(|(index, args)| {
                (args == ["--tmpfs", hidden.to_str().unwrap()]).then_some(index)
            });
        let masks: Vec<_> = masks.collect();
        assert!(!masks.is_empty(), "the account/source mask must remain");
        assert!(masks.iter().all(|mask| *mask < mount));
        assert!(!arguments.iter().any(|arg| arg == "--bind"));
        assert_eq!(
            arguments[arguments.len() - 2],
            "/tmp/seeddesk-checked-artifacts-0/seeddesk"
        );
        assert_eq!(arguments[arguments.len() - 1], "--seeddesk-build-id");
    }
}

#[test]
fn artifact_probe_identity_comes_from_the_effective_account() {
    let identity = current_account_identity().unwrap();
    assert_eq!(identity.uid, unsafe { libc::geteuid() });
    assert_eq!(identity.gid, unsafe { libc::getegid() });
    assert_ne!(identity.home, Path::new("/"));
    assert_ne!(identity.home, Path::new("/nonexistent"));
    let metadata = fs::symlink_metadata(&identity.home).unwrap();
    assert!(metadata.is_dir());
    assert!(!metadata.file_type().is_symlink());
    assert_eq!(metadata.uid(), identity.uid);

    let (context_identity, hidden) = current_artifact_probe_context().unwrap();
    assert_eq!(context_identity, identity);
    assert!(hidden.contains(&identity.home));
}

#[test]
fn artifact_probe_only_infers_real_release_checkout_layouts() {
    assert_eq!(
        inferred_artifact_project_root(Path::new(
            "/workspace/private-chat/target/release/seeddesk-desktop"
        )),
        Some(PathBuf::from("/workspace/private-chat"))
    );
    for protected in [
        "/proc/3132174/fd/48/seeddesk-desktop",
        "/tmp/seeddesk-mutator-artifacts.snapshot/seeddesk-desktop",
        "/workspace/private-chat/debug/seeddesk-desktop",
    ] {
        assert_eq!(
            inferred_artifact_project_root(Path::new(protected)),
            None,
            "protected or non-release path {protected} must not become a source mask"
        );
    }
}

#[test]
fn generation_copy_rejects_an_oversized_sparse_source_before_copying() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("oversized");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    let file = File::create(&source).unwrap();
    file.set_len(MAX_GENERATION_ARTIFACT_BYTES + 1).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
    let target = directory.path().join("target");
    assert!(copy_executable_with_mode_and_limit(
        &source,
        &target,
        0o700,
        Some(MAX_GENERATION_ARTIFACT_BYTES),
    )
    .is_err());
    assert!(!target.exists());
}

use super::*;
use std::os::unix::fs::symlink;

fn uid() -> u32 {
    unsafe { libc::geteuid() }
}
fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, bytes).unwrap();
}

#[test]
fn account_default_removes_programs_and_installation_receipts_but_preserves_personal_data() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    let sockets = root.path().join("run/seeddesk");
    let removed = [
        "artifact/seeddeskctl",
        "artifact-previous/seeddesk",
        "installations/aaaa/saved-build.json",
        "loaded-build.json",
        "suppress-ready-record.json",
        ".install-interrupted/seeddesk",
        "staged/bundle",
        "root-helpers/spawner/toolchain/rustc",
        "data/legacy-import-v1.json",
        "data/state/login-checkout",
        "socket-directory-v1.json",
        "socket-directory.lock",
        "login-build-notice-v1",
        "install.lock",
        "data-import.lock",
    ];
    for path in removed {
        write(runtime.join(path), b"installed");
    }
    write(
        runtime.join(seeddesk::locations::RUNTIME_LAYOUT_RECEIPT_NAME),
        b"activation",
    );
    let kept = [
        "session-provenance/ledger-v1.json",
        "data/state/desktop.json",
        "data/state/user-applications/app",
        "data/state/clipboard-history/0000000000000001/entry.json",
        "data/reports/crash",
        "data/performance/history",
        "data/legacy-conflicts/document",
        ".data-import-interrupted/document",
        "unknown/document",
    ];
    for path in kept {
        write(runtime.join(path), b"personal");
    }
    write(
        home.join(".local/share/seeddesk/app-repositories/project/local-commit"),
        b"person's work",
    );
    write(
        home.join(".local/state/seeddesk/session-program"),
        b"selection",
    );
    write(
        home.join(".local/state/seeddesk/.session-program-interrupted"),
        b"selection",
    );
    write(
        home.join(".local/state/seeddesk/recording-draft"),
        b"recording",
    );
    write(sockets.join("bus"), b"socket fixture");
    write(
        root.path().join("run/seeddesk.legacy-test/bus"),
        b"old socket fixture",
    );
    write(root.path().join("run/unrelated/socket"), b"unrelated");
    let options = Options::default();
    let rows = plan(&home, &sockets, &options, uid()).unwrap();
    let again = plan(&home, &sockets, &options, uid()).unwrap();
    assert_eq!(rows, again, "the account plan is deterministic");
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    for path in removed {
        assert!(!runtime.join(path).exists(), "left installation {path}");
    }
    assert!(!runtime
        .join(seeddesk::locations::RUNTIME_LAYOUT_RECEIPT_NAME)
        .exists());
    for path in kept {
        assert_eq!(
            fs::read(runtime.join(path)).unwrap(),
            b"personal",
            "lost {path}"
        );
    }
    assert!(!sockets.exists());
    assert!(!root.path().join("run/seeddesk.legacy-test").exists());
    assert!(root.path().join("run/unrelated/socket").exists());
    assert!(home
        .join(".local/share/seeddesk/app-repositories/project/local-commit")
        .exists());
    assert!(home.join(".local/state/seeddesk/recording-draft").exists());
    assert!(!home.join(".local/state/seeddesk/session-program").exists());
}

#[test]
fn frozen_staged_bundles_are_removed_without_changing_a_link_target() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    let staged = runtime.join("staged");
    let bundle = staged.join("bundles/frozen");
    let applications = bundle.join("applications");
    write(applications.join("app-calculator"), b"frozen program");
    fs::set_permissions(
        applications.join("app-calculator"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let outside = root.path().join("personal");
    write(outside.join("document"), b"keep");
    symlink(&outside, applications.join("external")).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o500)).unwrap();
    for directory in [&applications, &bundle, &staged.join("bundles"), &staged] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o500)).unwrap();
    }
    let rows = plan(
        &home,
        &root.path().join("run/seeddesk"),
        &Options::default(),
        uid(),
    )
    .unwrap();
    assert_eq!(fs::metadata(&applications).unwrap().mode() & 0o777, 0o500);
    let result = apply(&rows, uid(), &mut Vec::new());
    let external_mode = fs::metadata(&outside).unwrap().mode() & 0o777;
    // Leave even a failed regression removable by the test fixture's cleanup.
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();
    for directory in [&staged, &staged.join("bundles"), &bundle, &applications] {
        if directory.exists() {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    result.unwrap();
    assert!(!staged.exists());
    assert_eq!(external_mode, 0o500);
    assert_eq!(fs::read(outside.join("document")).unwrap(), b"keep");
}

#[test]
fn writable_removal_preparation_refuses_a_foreign_directory_without_chmod() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("foreign");
    write(directory.join("keep"), b"keep");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o555)).unwrap();
    let result = inspect_below(
        &File::open(root.path()).unwrap(),
        std::ffi::OsStr::new("foreign"),
        uid().wrapping_add(1),
        &mut 100,
        64,
        true,
    );
    let mode = fs::metadata(&directory).unwrap().mode() & 0o777;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err());
    assert_eq!(mode, 0o555);
    assert_eq!(fs::read(directory.join("keep")).unwrap(), b"keep");
}

#[test]
fn purge_removes_only_selected_state_and_history_even_after_an_interrupted_import() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    for path in [
        "artifact/seeddeskctl",
        "data/state/desktop.json",
        "data/state/user-applications/app",
        "data/state/clipboard-history/0000000000000001/entry.json",
        "data/state/clipboard-history/0000000000000001/form-0",
        "data/reports/crash",
        "data/performance/history",
        "data/application-crashes/core",
    ] {
        write(runtime.join(path), b"selected");
    }
    // The spool only ever holds unlinked files, so it is left empty.
    fs::create_dir_all(runtime.join("data/state/clipboard-spool")).unwrap();
    for path in [
        "data/legacy-conflicts/draft",
        ".data-import-old/data/state/desktop.json",
        "data/unknown-document",
    ] {
        write(runtime.join(path), b"recoverable");
    }
    let options = Options {
        purge: true,
        ..Options::default()
    };
    let rows = plan(&home, &root.path().join("run/seeddesk"), &options, uid()).unwrap();
    for name in ["clipboard-history", "clipboard-spool"] {
        let path = runtime.join("data/state").join(name);
        assert!(
            rows.iter().any(|row| row.path == path && !row.empty_only),
            "the purge plan names {name}"
        );
    }
    let mut output = Vec::new();
    apply(&rows, uid(), &mut output).unwrap();
    let output = String::from_utf8(output).unwrap();
    let state = format!("Kept {}:", runtime.join("data/state").display());
    assert!(!output.contains(&state), "{output}");
    assert!(!runtime.join("artifact").exists());
    assert!(!runtime.join("data/state").exists());
    assert!(!runtime.join("data/reports").exists());
    assert!(!runtime.join("data/performance").exists());
    assert!(runtime.join("data/legacy-conflicts/draft").exists());
    assert!(runtime
        .join(".data-import-old/data/state/desktop.json")
        .exists());
    assert!(runtime.join("data/unknown-document").exists());
}

#[test]
fn disable_withdraws_the_account_selection_and_keeps_every_program_and_state_file() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    write(runtime.join("artifact/seeddeskctl"), b"installed");
    write(
        home.join(".local/state/seeddesk/session-program"),
        b"selection",
    );
    let rows = plan(
        &home,
        &root.path().join("run/seeddesk"),
        &Options {
            disable: true,
            ..Options::default()
        },
        uid(),
    )
    .unwrap();
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    assert!(!home.join(".local/state/seeddesk/session-program").exists());
    assert!(runtime.join("artifact/seeddeskctl").exists());
}

#[test]
fn a_leaf_link_is_unlinked_without_following_it_and_a_linked_parent_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    let other = root.path().join("other");
    write(other.join("document"), b"unrelated");
    fs::create_dir_all(&runtime).unwrap();
    symlink(&other, runtime.join("artifact")).unwrap();
    let rows = plan(
        &home,
        &root.path().join("run/seeddesk"),
        &Options::default(),
        uid(),
    )
    .unwrap();
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    assert_eq!(fs::read(other.join("document")).unwrap(), b"unrelated");
    fs::create_dir_all(&runtime).unwrap();
    symlink(&other, runtime.join("root-helpers")).unwrap();
    assert!(plan(
        &home,
        &root.path().join("run/seeddesk"),
        &Options::default(),
        uid()
    )
    .is_err());
    assert!(other.join("document").exists());
}

#[test]
fn a_changed_top_level_inode_is_preserved_after_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    write(runtime.join("artifact/seeddeskctl"), b"installed");
    let rows = plan(
        &home,
        &root.path().join("run/seeddesk"),
        &Options::default(),
        uid(),
    )
    .unwrap();
    fs::rename(runtime.join("artifact"), runtime.join("replaced-artifact")).unwrap();
    write(runtime.join("artifact/document"), b"replacement");
    assert!(apply(&rows, uid(), &mut Vec::new()).is_err());
    assert_eq!(
        fs::read(runtime.join("artifact/document")).unwrap(),
        b"replacement"
    );
}

#[test]
fn removal_refuses_foreign_ownership_before_changing_anything() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    write(&file, b"kept");
    let directory = File::open(root.path()).unwrap();
    assert!(inspect_at(
        &directory,
        std::ffi::OsStr::new("file"),
        uid().wrapping_add(1),
        &mut 100
    )
    .is_err());
    assert_eq!(fs::read(file).unwrap(), b"kept");
}

#[test]
fn a_fresh_account_installation_can_be_removed_without_any_legacy_artifact_or_data() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    write(runtime.join("artifact/seeddeskctl"), b"installed");
    let rows = plan(
        &home,
        &root.path().join("run/seeddesk"),
        &Options::default(),
        uid(),
    )
    .unwrap();
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    assert!(!runtime.exists());
    assert!(!home.join(".local/share/seeddesk").exists());
}

#[test]
fn account_phase_requires_a_complete_credential_and_capability_drop() {
    let status = "CapInh:\t00000000\nCapPrm:\t00000000\nCapEff:\t00000000\nCapAmb:\t00000000\n";
    require_account_credentials([1000; 3], [1000; 3], status).unwrap();
    for user in [[0; 3], [1000, 1000, 0], [0, 1000, 1000], [1000, 0, 1000]] {
        assert!(require_account_credentials(user, [1000; 3], status).is_err());
    }
    assert!(require_account_credentials([1000; 3], [1000, 1000, 0], status).is_err());
    for name in ["CapInh:", "CapPrm:", "CapEff:", "CapAmb:"] {
        assert!(require_account_credentials(
            [1000; 3],
            [1000; 3],
            &status.replace(&format!("{name}\t00000000"), &format!("{name}\t00000001"))
        )
        .is_err());
    }
    assert!(require_account_credentials([1000; 3], [1000; 3], "").is_err());
}

#[test]
fn a_partial_removal_keeps_the_current_account_controller_until_other_work_succeeds() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    write(runtime.join("artifact/seeddeskctl"), b"current controller");
    write(runtime.join("staged/bundle"), b"staging");
    write(runtime.join("install.lock"), b"lock");
    let rows = plan(
        &home,
        &root.path().join("run/seeddesk"),
        &Options::default(),
        uid(),
    )
    .unwrap();
    let artifact = rows
        .iter()
        .position(|row| row.path == runtime.join("artifact"))
        .unwrap();
    let staged = rows
        .iter()
        .position(|row| row.path == runtime.join("staged"))
        .unwrap();
    let lock = rows
        .iter()
        .position(|row| row.path == runtime.join("install.lock"))
        .unwrap();
    assert!(staged < artifact && artifact < lock);
    // Rename aside instead of deleting so ext4 cannot reuse the inode for the replacement.
    fs::rename(runtime.join("staged"), root.path().join("staged-confirmed")).unwrap();
    write(runtime.join("staged/replacement"), b"keep");
    assert!(apply(&rows, uid(), &mut Vec::new()).is_err());
    assert_eq!(
        fs::read(runtime.join("artifact/seeddeskctl")).unwrap(),
        b"current controller"
    );
}

#[test]
fn purge_removes_login_notice_and_session_provenance_ledger_and_empty_runtime() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    let sockets = root.path().join("run/seeddesk");
    for path in [
        "artifact/seeddeskctl",
        "login-build-notice-v1",
        "session-provenance/ledger-v1.json",
        "data/state/desktop.json",
    ] {
        write(runtime.join(path), b"runtime");
    }
    let options = Options {
        purge: true,
        ..Options::default()
    };
    let rows = plan(&home, &sockets, &options, uid()).unwrap();
    let ledger_index = rows
        .iter()
        .position(|row| row.path == runtime.join("session-provenance/ledger-v1.json"))
        .unwrap();
    let provenance_dir_index = rows
        .iter()
        .position(|row| row.path == runtime.join("session-provenance") && row.empty_only)
        .unwrap();
    let runtime_dir_index = rows
        .iter()
        .position(|row| row.path == runtime && row.empty_only)
        .unwrap();
    assert!(ledger_index < provenance_dir_index && provenance_dir_index < runtime_dir_index);
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    assert!(!runtime.join("login-build-notice-v1").exists());
    assert!(!runtime.join("session-provenance").exists());
    assert!(!runtime.exists());
    assert!(!home.join(".local/share/seeddesk").exists());

    write(runtime.join("login-build-notice-v1"), b"notice");
    write(runtime.join("session-provenance/ledger-v1.json"), b"ledger");
    write(runtime.join("session-provenance/unknown.json"), b"keep");
    let rows = plan(&home, &sockets, &options, uid()).unwrap();
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    assert!(!runtime.join("login-build-notice-v1").exists());
    assert!(!runtime.join("session-provenance/ledger-v1.json").exists());
    assert_eq!(
        fs::read(runtime.join("session-provenance/unknown.json")).unwrap(),
        b"keep"
    );

    write(runtime.join("login-build-notice-v1"), b"notice");
    write(runtime.join("session-provenance/ledger-v1.json"), b"ledger");
    let disable = Options {
        disable: true,
        ..Options::default()
    };
    let rows = plan(&home, &sockets, &disable, uid()).unwrap();
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    assert!(runtime.join("login-build-notice-v1").exists());
    assert!(runtime.join("session-provenance/ledger-v1.json").exists());
}

#[test]
fn saved_builds_uninstall_respects_disable_leaf_symlinks_and_load_lock_contention() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let runtime = home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    let sockets = root.path().join("run/seeddesk");
    let saved_build_id = "a".repeat(64);
    let saved_build_dir = runtime.join("installations").join(&saved_build_id);
    write(runtime.join("install.lock"), b"");
    write(runtime.join("data-import.lock"), b"");
    write(runtime.join("installations/installations.lock"), b"");
    write(saved_build_dir.join(".load.lock"), b"");
    for lock in [
        runtime.join("install.lock"),
        runtime.join("data-import.lock"),
        runtime.join("installations/installations.lock"),
        saved_build_dir.join(".load.lock"),
    ] {
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    }
    write(saved_build_dir.join("saved-build.json"), b"{\"version\":1}");
    write(saved_build_dir.join("artifact/seeddeskctl"), b"frozen");
    write(runtime.join("artifact/seeddeskctl"), b"active");
    fs::set_permissions(
        saved_build_dir.join("artifact"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    write(runtime.join("loaded-build.json"), b"{\"version\":1}");
    write(
        runtime.join("suppress-ready-record.json"),
        b"{\"version\":1}",
    );

    let disable_rows = plan(
        &home,
        &sockets,
        &Options {
            disable: true,
            ..Options::default()
        },
        uid(),
    )
    .unwrap();
    apply(&disable_rows, uid(), &mut Vec::new()).unwrap();
    assert!(saved_build_dir.join("saved-build.json").exists());
    assert!(runtime.join("loaded-build.json").exists());
    assert!(runtime.join("suppress-ready-record.json").exists());

    let held_load = seeddesk::lock_diagnostics::HeldFlock::acquire(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(saved_build_dir.join(".load.lock"))
            .unwrap(),
        seeddesk::lock_diagnostics::LockMode::Shared,
        false,
        seeddesk::lock_diagnostics::CrossProcessLockPurpose::SavedBuildsStore,
    )
    .unwrap()
    .expect("acquire shared .load.lock");
    let mut locks = Vec::new();
    let err = acquire_runtime_locks(&runtime, uid(), true, &mut locks)
        .unwrap_err()
        .to_string();
    assert!(err.contains("saved-build load is active"), "{err}");
    drop(locks);
    // With `removing_runtime=false` (`--disable`), `acquire_runtime_locks` leaves `installations/`
    // alone so it succeeds even with `.load.lock` held or `runtime/` on another
    // filesystem/bind-mount (unlike `removing_runtime=true`, which refuses mounted `runtime/`).
    let mut disable_locks = Vec::new();
    acquire_runtime_locks(&runtime, uid(), false, &mut disable_locks).unwrap();
    assert_eq!(
        disable_locks.len(),
        2,
        "expected only install.lock + data-import.lock"
    );
    drop(disable_locks);

    let mut mounted_disable_locks = Vec::new();
    acquire_runtime_locks_with_mount_check(
        &runtime,
        uid(),
        false,
        &mut mounted_disable_locks,
        |_, _| Ok(false),
    )
    .unwrap();
    assert_eq!(
        mounted_disable_locks.len(),
        2,
        "--disable must succeed on a mounted runtime/ and still hold install.lock + data-import.lock"
    );
    drop(mounted_disable_locks);

    let mut mounted_remove_locks = Vec::new();
    let mounted_err = acquire_runtime_locks_with_mount_check(
        &runtime,
        uid(),
        true,
        &mut mounted_remove_locks,
        |_, _| Ok(false),
    )
    .unwrap_err()
    .to_string();
    assert!(
        mounted_err.contains("keep mounted account subtree"),
        "{mounted_err}"
    );
    drop(mounted_remove_locks);
    drop(held_load);

    let held_store = seeddesk::lock_diagnostics::HeldFlock::acquire(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(runtime.join("installations/installations.lock"))
            .unwrap(),
        seeddesk::lock_diagnostics::LockMode::Exclusive,
        false,
        seeddesk::lock_diagnostics::CrossProcessLockPurpose::SavedBuildsStore,
    )
    .unwrap()
    .expect("acquire exclusive installations.lock");
    let mut locks = Vec::new();
    let err = acquire_runtime_locks(&runtime, uid(), true, &mut locks)
        .unwrap_err()
        .to_string();
    assert!(err.contains("saved-build operation is active"), "{err}");
    drop(locks);
    drop(held_store);

    for lock_name in ["install.lock", "data-import.lock"] {
        let held_install = seeddesk::lock_diagnostics::HeldFlock::acquire(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(runtime.join(lock_name))
                .unwrap(),
            seeddesk::lock_diagnostics::LockMode::Exclusive,
            false,
            seeddesk::lock_diagnostics::CrossProcessLockPurpose::LauncherLaunch,
        )
        .unwrap()
        .expect("acquire exclusive runtime lock");
        let mut locks = Vec::new();
        let err = acquire_runtime_locks(&runtime, uid(), true, &mut locks)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("account installation or data import is active"),
            "{lock_name}: {err}"
        );
        drop(locks);
        drop(held_install);
    }

    // Symlink, hardlink (nlink > 1), FIFO, and group-accessible .load.lock files
    // are all refused without blocking or truncating their targets.
    let outside = root.path().join("outside-target");
    write(&outside, b"untouched");
    let bad_saved_build = runtime.join("installations").join("b".repeat(64));
    fs::create_dir_all(&bad_saved_build).unwrap();

    symlink(&outside, bad_saved_build.join(".load.lock")).unwrap();
    let mut locks = Vec::new();
    assert!(acquire_runtime_locks(&runtime, uid(), true, &mut locks).is_err());
    drop(locks);
    fs::remove_file(bad_saved_build.join(".load.lock")).unwrap();

    fs::hard_link(&outside, bad_saved_build.join(".load.lock")).unwrap();
    let mut locks = Vec::new();
    assert!(acquire_runtime_locks(&runtime, uid(), true, &mut locks).is_err());
    drop(locks);
    fs::remove_file(bad_saved_build.join(".load.lock")).unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"untouched");

    let fifo_path = bad_saved_build.join(".load.lock");
    let c_fifo = std::ffi::CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let mut locks = Vec::new();
    assert!(acquire_runtime_locks(&runtime, uid(), true, &mut locks).is_err());
    drop(locks);
    fs::remove_file(&fifo_path).unwrap();

    write(bad_saved_build.join(".load.lock"), b"");
    fs::set_permissions(
        bad_saved_build.join(".load.lock"),
        fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    let mut locks = Vec::new();
    assert!(acquire_runtime_locks(&runtime, uid(), true, &mut locks).is_err());
    drop(locks);
    fs::remove_dir_all(&bad_saved_build).unwrap();

    symlink(&outside, runtime.join("installations/stray-link")).unwrap();
    let rows = plan(&home, &sockets, &Options::default(), uid()).unwrap();
    let pos = |rel: &str| {
        rows.iter()
            .position(|row| row.path == runtime.join(rel))
            .unwrap_or_else(|| panic!("missing {rel} in plan"))
    };
    let artifact_pos = pos("artifact");
    for early in [
        "installations",
        "loaded-build.json",
        "suppress-ready-record.json",
    ] {
        assert!(
            pos(early) < artifact_pos,
            "{early} must be removed in phase 0 before artifact"
        );
    }
    for lock_name in ["install.lock", "data-import.lock"] {
        assert!(
            artifact_pos < pos(lock_name),
            "artifact must be removed before {lock_name}"
        );
    }
    let mut locks = Vec::new();
    acquire_runtime_locks(&runtime, uid(), true, &mut locks).unwrap();
    assert_eq!(
        locks.len(),
        4,
        "expected install.lock + data-import.lock + installations.lock + .load.lock"
    );
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    drop(locks);
    assert!(!runtime.join("installations").exists());
    assert!(!runtime.join("loaded-build.json").exists());
    assert!(!runtime.join("suppress-ready-record.json").exists());
    assert_eq!(fs::read(&outside).unwrap(), b"untouched");

    write(saved_build_dir.join("saved-build.json"), b"{\"version\":1}");
    write(runtime.join("loaded-build.json"), b"{\"version\":1}");
    write(
        runtime.join("suppress-ready-record.json"),
        b"{\"version\":1}",
    );
    let purge_rows = plan(
        &home,
        &sockets,
        &Options {
            purge: true,
            ..Options::default()
        },
        uid(),
    )
    .unwrap();
    apply(&purge_rows, uid(), &mut Vec::new()).unwrap();
    assert!(!runtime.join("installations").exists());
    assert!(!runtime.join("loaded-build.json").exists());
    assert!(!runtime.join("suppress-ready-record.json").exists());

    write(saved_build_dir.join("artifact/seeddeskctl"), b"frozen");
    write(saved_build_dir.join("saved-build.json"), b"{\"version\":1}");
    write(saved_build_dir.join(".load.lock"), b"");
    write(runtime.join("installations/installations.lock"), b"");
    let runtime_dir = File::open(&runtime).unwrap();
    let mut removed = Vec::new();
    super::super::remove_at(
        &runtime_dir,
        std::ffi::OsStr::new("installations"),
        runtime.join("installations").to_str().unwrap(),
        &mut removed,
    )
    .unwrap();
    let idx = |suffix: &str| {
        removed
            .iter()
            .position(|item| item.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing {suffix} in {removed:?}"))
    };
    assert!(
        idx(&format!("/{saved_build_id}/artifact/seeddeskctl"))
            < idx(&format!("/{saved_build_id}/.load.lock"))
    );
    assert!(
        idx(&format!("/{saved_build_id}/saved-build.json"))
            < idx(&format!("/{saved_build_id}/.load.lock"))
    );
    assert!(idx(&format!("/{saved_build_id}")) < idx("/installations/installations.lock"));

    let link_home = root.path().join("link-home");
    let external_local = root.path().join("external-local");
    fs::create_dir_all(external_local.join("share/seeddesk/runtime")).unwrap();
    fs::create_dir_all(&link_home).unwrap();
    symlink(&external_local, link_home.join(".local")).unwrap();
    let linked_runtime = link_home.join(seeddesk::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE);
    let mut locks = Vec::new();
    assert!(acquire_runtime_locks(&linked_runtime, uid(), true, &mut locks).is_err());
    drop(locks);

    let outside_dir = root.path().join("outside-dir");
    write(outside_dir.join("keep"), b"personal");
    fs::create_dir_all(&runtime).unwrap();
    symlink(&outside_dir, runtime.join("installations")).unwrap();
    let mut locks = Vec::new();
    acquire_runtime_locks(&runtime, uid(), true, &mut locks).unwrap();
    assert!(locks.is_empty());
    let rows = plan(&home, &sockets, &Options::default(), uid()).unwrap();
    apply(&rows, uid(), &mut Vec::new()).unwrap();
    assert!(fs::symlink_metadata(runtime.join("installations")).is_err());
    assert_eq!(fs::read(outside_dir.join("keep")).unwrap(), b"personal");

    fs::create_dir_all(runtime.join("installations/saved-build-a")).unwrap();
    write(runtime.join("install.lock"), b"");
    fs::set_permissions(
        runtime.join("install.lock"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let mut locks = Vec::new();
    assert!(acquire_runtime_locks(&runtime, uid().wrapping_add(1), true, &mut locks).is_err());
    drop(locks);

    // Exceeding MAX_INSTALLATIONS_ENTRIES refuses lock inspection cleanly.
    let inst_root = runtime.join("installations");
    for i in 0..=256 {
        fs::create_dir_all(inst_root.join(format!("entry-{i:04}"))).unwrap();
    }
    let mut locks = Vec::new();
    let err = acquire_runtime_locks(&runtime, uid(), true, &mut locks)
        .unwrap_err()
        .to_string();
    assert!(err.contains("entry inspection limit"), "{err}");
    drop(locks);
}

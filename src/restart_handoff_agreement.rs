//! What `crates/seeddesk-core` states about kept builds, held to the frozen
//! restart handoff.
//!
//! The handoff (`src/restart_handoff.rs`) stays whole and unchanged in this
//! package, and nothing else may depend on this package, so the core states
//! the values it shares with the handoff itself and applies the handoff's rule
//! for whether a build is kept: where the store lives, which executable every
//! kept build holds, the size limits, and the presence check the Mutator asks
//! before it restarts. These tests are the one place both copies meet. Each
//! value has to equal the frozen one, both presence checks have to answer
//! alike for every shape an entry can take, and every kind of entry the core's
//! store writes has to be one the frozen handoff finds and copies whole.

use std::{
    fs::{self, File},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

use seeddesk_core::{
    canonical_build::{
        self, retain_canonical_build, retain_unchanged_canonical_build,
        retain_ungated_canonical_build, CanonicalBuildProof, CANONICAL_BUILD_RECEIPT_NAME,
        REQUIRED_CANONICAL_BUILD_OUTPUTS,
    },
    repository_apps::GateScope,
};

use crate::restart_handoff;

#[test]
fn the_core_states_every_value_it_shares_with_the_frozen_handoff() {
    assert_eq!(
        canonical_build::CANONICAL_BUILD_STORE_RELATIVE,
        restart_handoff::KEPT_BUILD_STORE_RELATIVE
    );
    assert_eq!(
        canonical_build::KEPT_BUILD_CONTROLLER,
        restart_handoff::KEPT_BUILD_CONTROLLER
    );
    assert_eq!(
        canonical_build::MAX_KEPT_BUILD_ENTRIES,
        restart_handoff::MAX_KEPT_BUILD_ENTRIES
    );
    assert_eq!(
        canonical_build::MAX_KEPT_BUILD_FILE_BYTES,
        restart_handoff::MAX_KEPT_BUILD_FILE_BYTES
    );
    assert_eq!(
        canonical_build::MAX_KEPT_BUILD_BYTES,
        restart_handoff::MAX_KEPT_BUILD_BYTES
    );
}

/// Both answers to "is a build kept for this commit?", side by side: the
/// directory each names and whether each finds a build there. An error is
/// compared as an error, whatever it says.
fn presence(git_common: &Path, commit: &str) -> [(Option<PathBuf>, Option<bool>); 2] {
    [
        (
            canonical_build::kept_build_directory(git_common, commit).ok(),
            canonical_build::kept_build_is_present(git_common, commit).ok(),
        ),
        (
            restart_handoff::kept_build_directory(git_common, commit).ok(),
            restart_handoff::kept_build_is_present(git_common, commit).ok(),
        ),
    ]
}

#[test]
fn both_presence_checks_answer_alike_for_every_shape_of_entry() {
    let temporary = tempfile::tempdir().unwrap();
    let git_common = temporary.path().join("git");
    let store = git_common.join(restart_handoff::KEPT_BUILD_STORE_RELATIVE);

    let commit = |digit: char| digit.to_string().repeat(40);
    let entry = |commit: &str| store.join(commit);
    let mut cases: Vec<(&str, String, Option<bool>)> = Vec::new();

    cases.push(("no store", commit('0'), Some(false)));
    fs::create_dir_all(&store).unwrap();
    cases.push(("no entry", commit('1'), Some(false)));
    cases.push(("an uppercase commit", "A".repeat(40), None));
    cases.push(("an abbreviated commit", "a".repeat(12), None));
    cases.push((
        "a 64-digit commit with no entry",
        "b".repeat(64),
        Some(false),
    ));

    let file = commit('2');
    seeddesk_atomic_file::write(entry(&file), "not a directory").unwrap();
    cases.push(("an entry that is a file", file, None));

    let target = temporary.path().join("elsewhere");
    fs::create_dir(&target).unwrap();
    seeddesk_atomic_file::write(target.join("seeddeskctl"), "controller").unwrap();
    fs::set_permissions(
        target.join("seeddeskctl"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let linked = commit('3');
    symlink(&target, entry(&linked)).unwrap();
    cases.push(("an entry that is a symbolic link", linked, None));

    let empty = commit('4');
    fs::create_dir(entry(&empty)).unwrap();
    cases.push(("an entry without a controller", empty, None));

    let directory_controller = commit('5');
    fs::create_dir_all(entry(&directory_controller).join("seeddeskctl")).unwrap();
    cases.push((
        "a controller that is a directory",
        directory_controller,
        None,
    ));

    let linked_controller = commit('6');
    fs::create_dir(entry(&linked_controller)).unwrap();
    symlink(
        target.join("seeddeskctl"),
        entry(&linked_controller).join("seeddeskctl"),
    )
    .unwrap();
    cases.push((
        "a controller that is a symbolic link",
        linked_controller,
        None,
    ));

    let plain_controller = commit('7');
    fs::create_dir(entry(&plain_controller)).unwrap();
    seeddesk_atomic_file::write(entry(&plain_controller).join("seeddeskctl"), "controller")
        .unwrap();
    fs::set_permissions(
        entry(&plain_controller).join("seeddeskctl"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    cases.push((
        "a controller that is not executable",
        plain_controller,
        None,
    ));

    let kept = commit('8');
    fs::create_dir(entry(&kept)).unwrap();
    seeddesk_atomic_file::write(entry(&kept).join("seeddeskctl"), "controller").unwrap();
    fs::set_permissions(
        entry(&kept).join("seeddeskctl"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    cases.push(("a kept build", kept, Some(true)));

    for (shape, commit, expected) in cases {
        let [core, frozen] = presence(&git_common, &commit);
        assert_eq!(core, frozen, "{shape}");
        assert_eq!(frozen.1, expected, "{shape}");
    }
}

fn write_complete_release(path: &Path) {
    fs::create_dir(path).unwrap();
    // A group-writable directory of group-writable executables is what an
    // account with a private group emits; state those bits rather than
    // inheriting this test process's umask.
    fs::set_permissions(path, fs::Permissions::from_mode(0o775)).unwrap();
    for name in REQUIRED_CANONICAL_BUILD_OUTPUTS
        .iter()
        .copied()
        .chain(["seeddesk-app-example", "future-executable"])
    {
        let artifact = path.join(name);
        seeddesk_atomic_file::write(&artifact, format!("accepted {name}")).unwrap();
        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o775)).unwrap();
    }
    seeddesk_atomic_file::write(path.join("ignored-metadata"), "not executable").unwrap();
}

/// An installed restart worker reads the core's store through the frozen
/// handoff alone, never through the core. Whatever kind of entry the store
/// writes has to be one it can find and copy whole.
#[test]
fn every_kind_of_kept_build_satisfies_the_frozen_restart_handoff() {
    let temporary = tempfile::tempdir().unwrap();
    let git_common = temporary.path().join("git");
    fs::create_dir(&git_common).unwrap();
    fs::create_dir(git_common.join("seeddesk")).unwrap();
    let release = temporary.path().join("release");
    write_complete_release(&release);

    let gated = "1".repeat(40);
    let built = "2".repeat(40);
    let documentation = "3".repeat(40);
    let applications = "4".repeat(40);
    drop(retain_canonical_build(&git_common, &release, &gated, &GateScope::Full).unwrap());
    drop(retain_ungated_canonical_build(&git_common, &release, &built).unwrap());
    drop(retain_unchanged_canonical_build(&git_common, &gated, &documentation).unwrap());
    drop(
        retain_canonical_build(
            &git_common,
            &release,
            &applications,
            &GateScope::apps(["example".to_owned()]).unwrap(),
        )
        .unwrap(),
    );

    for head in [&gated, &built, &documentation, &applications] {
        let proof = CanonicalBuildProof::open(&git_common, head)
            .unwrap()
            .unwrap();
        let mut expected = proof
            .artifact_paths()
            .unwrap()
            .into_iter()
            .map(|(name, _)| restart_handoff::StagedFile {
                name,
                executable: true,
            })
            .chain([restart_handoff::StagedFile {
                name: CANONICAL_BUILD_RECEIPT_NAME.into(),
                executable: false,
            }])
            .collect::<Vec<_>>();
        expected.sort_by(|left, right| left.name.cmp(&right.name));
        drop(proof);

        assert!(canonical_build::kept_build_is_present(&git_common, head).unwrap());
        assert!(restart_handoff::kept_build_is_present(&git_common, head).unwrap());
        let source = restart_handoff::open_kept_build(&git_common, head)
            .unwrap()
            .expect("the handoff finds the kept build where the store wrote it");
        let staging = temporary.path().join(format!("restart-{head}"));
        fs::create_dir(&staging).unwrap();
        let mut staged =
            restart_handoff::copy_kept_build(&source, &File::open(&staging).unwrap()).unwrap();
        staged.sort_by(|left, right| left.name.cmp(&right.name));
        assert_eq!(staged, expected, "{head}");
        assert_eq!(
            fs::read_to_string(staging.join("seeddeskctl")).unwrap(),
            "accepted seeddeskctl"
        );
    }
}

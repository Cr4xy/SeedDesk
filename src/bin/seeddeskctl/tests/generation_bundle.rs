use super::support::{write_test_desktop, write_test_renderer};
use crate::generation::bundle::{
    generation_bundle_application_paths, generation_bundle_content_id,
    make_directory_tree_writable, validate_generation_bundle_sizes,
    validate_sealed_generation_bundle,
};
use crate::generation::canonical::validate_published_candidate_at;
use crate::generation::publication::publish_generation_to;
use seeddesk::desktop_protocol::{MAX_APPLICATIONS, MAX_GENERATION_ARTIFACT_BYTES};
use std::collections::BTreeMap;
use std::fs;
use std::fs::File;
use std::os::unix::fs::PermissionsExt;
#[test]
fn generation_catalog_rejects_oversized_artifacts_aggregates_and_counts() {
    let root = tempfile::tempdir().unwrap();
    let oversized = root.path().join("oversized");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    File::create(&oversized)
        .unwrap()
        .set_len(MAX_GENERATION_ARTIFACT_BYTES + 1)
        .unwrap();
    let renderer = root.path().join("renderer");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    File::create(&renderer).unwrap().set_len(1).unwrap();
    assert!(validate_generation_bundle_sizes(&oversized, &renderer, &BTreeMap::new()).is_err());

    let desktop = root.path().join("desktop");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    File::create(&desktop).unwrap().set_len(1).unwrap();
    assert!(validate_generation_bundle_sizes(&desktop, &oversized, &BTreeMap::new()).is_err());
    let mut aggregate = BTreeMap::new();
    for index in 0..4 {
        let artifact = root.path().join(format!("aggregate-{index}"));
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        File::create(&artifact)
            .unwrap()
            .set_len(MAX_GENERATION_ARTIFACT_BYTES)
            .unwrap();
        aggregate.insert(format!("app-{index}"), artifact);
    }
    assert!(validate_generation_bundle_sizes(&desktop, &renderer, &aggregate).is_err());

    let bundle = root.path().join("bundle");
    fs::create_dir(&bundle).unwrap();
    fs::create_dir(bundle.join("applications")).unwrap();
    seeddesk_atomic_file::write(bundle.join("seeddesk-desktop"), b"desktop").unwrap();
    seeddesk_atomic_file::write(bundle.join("seeddesk-renderer"), b"renderer").unwrap();
    for index in 0..=MAX_APPLICATIONS {
        seeddesk_atomic_file::write(
            bundle.join("applications").join(format!("app-{index}")),
            b"app",
        )
        .unwrap();
    }
    assert!(generation_bundle_application_paths(&bundle).is_err());
}

#[test]
fn corrupt_content_addressed_bundle_is_replaced_by_identical_source() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop(&desktop, "repairable");
    write_test_renderer(&renderer, "repairable-renderer");
    let applications = BTreeMap::new();
    let candidate_id = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        true,
    )
    .unwrap();
    let bundle = catalog.join(&candidate_id);
    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        bundle.join("applications"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::set_permissions(
        bundle.join("seeddesk-desktop"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    seeddesk_atomic_file::write(bundle.join("seeddesk-desktop"), b"corrupt").unwrap();

    let repaired = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        true,
    )
    .unwrap();
    assert_eq!(repaired, candidate_id);
    assert_eq!(generation_bundle_content_id(&bundle).unwrap(), candidate_id);
    assert_eq!(
        fs::read(bundle.join("seeddesk-desktop")).unwrap(),
        fs::read(desktop).unwrap()
    );
    assert_eq!(
        fs::read(bundle.join("seeddesk-renderer")).unwrap(),
        fs::read(renderer).unwrap()
    );

    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        bundle.join("applications"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
}

#[test]
fn mode_tampered_content_addressed_bundle_is_quarantined_and_replaced() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop(&desktop, "mode-repairable");
    write_test_renderer(&renderer, "mode-repairable-renderer");
    let applications = BTreeMap::new();
    let candidate_id = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        true,
    )
    .unwrap();
    let bundle = catalog.join(&candidate_id);
    let published_desktop = bundle.join("seeddesk-desktop");
    fs::set_permissions(&published_desktop, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(validate_published_candidate_at(&catalog, &candidate_id).is_err());

    assert_eq!(
        publish_generation_to(
            &catalog,
            &canonical,
            &desktop,
            &renderer,
            &applications,
            true,
        )
        .unwrap(),
        candidate_id
    );
    validate_published_candidate_at(&catalog, &candidate_id).unwrap();
    assert_eq!(
        fs::symlink_metadata(&published_desktop)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o500
    );

    let published_renderer = bundle.join("seeddesk-renderer");
    fs::set_permissions(&published_renderer, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(validate_sealed_generation_bundle(&bundle).is_err());
    assert!(validate_published_candidate_at(&catalog, &candidate_id).is_err());

    assert_eq!(
        publish_generation_to(
            &catalog,
            &canonical,
            &desktop,
            &renderer,
            &applications,
            true,
        )
        .unwrap(),
        candidate_id
    );
    validate_published_candidate_at(&catalog, &candidate_id).unwrap();
    assert_eq!(
        fs::symlink_metadata(&published_renderer)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o500
    );

    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        bundle.join("applications"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
}

#[test]
fn generation_bundle_rejects_missing_or_unsealed_renderer() {
    let root = tempfile::tempdir().unwrap();
    let bundle = root.path().join("missing-renderer");
    fs::create_dir(&bundle).unwrap();
    fs::create_dir(bundle.join("applications")).unwrap();
    seeddesk_atomic_file::write(bundle.join("seeddesk-desktop"), b"desktop").unwrap();
    assert!(generation_bundle_application_paths(&bundle).is_err());
    assert!(generation_bundle_content_id(&bundle).is_err());

    seeddesk_atomic_file::write(bundle.join("seeddesk-renderer"), b"renderer").unwrap();
    for path in [
        bundle.join("seeddesk-desktop"),
        bundle.join("applications"),
        bundle.clone(),
    ] {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
    }
    assert!(validate_sealed_generation_bundle(&bundle).is_err());

    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        bundle.join("seeddesk-renderer"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o500)).unwrap();
    validate_sealed_generation_bundle(&bundle).unwrap();

    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        bundle.join("applications"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
}

#[test]
fn generation_content_id_has_a_stable_cross_component_encoding() {
    let root = tempfile::tempdir().unwrap();
    let bundle = root.path().join("bundle");
    fs::create_dir(&bundle).unwrap();
    fs::create_dir(bundle.join("applications")).unwrap();
    seeddesk_atomic_file::write(bundle.join("seeddesk-desktop"), b"candidate").unwrap();
    seeddesk_atomic_file::write(bundle.join("seeddesk-renderer"), b"renderer").unwrap();
    assert_eq!(
        generation_bundle_content_id(&bundle).unwrap(),
        "7b2e2d08373eff65b5ca08114e4e4e4776e1ff01589ba691d124c26607c9fcc9"
    );
}

#[test]
fn unsealing_a_tree_opens_every_directory_and_changes_no_link_target() {
    let mode =
        |path: &std::path::Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777;
    let set_mode = |path: &std::path::Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap()
    };
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    seeddesk_atomic_file::write(outside.join("personal"), b"kept").unwrap();
    set_mode(&outside, 0o500);
    let tree = root.path().join("tree");
    let directories = [
        tree.join("a/b/c"),
        tree.join("a/b"),
        tree.join("a"),
        tree.clone(),
    ];
    fs::create_dir_all(&directories[0]).unwrap();
    seeddesk_atomic_file::write(directories[0].join("program"), b"bytes").unwrap();
    std::os::unix::fs::symlink(&outside, tree.join("a/outside-link")).unwrap();
    std::os::unix::fs::symlink(&outside, root.path().join("top-link")).unwrap();
    for (directory, sealed) in directories.iter().zip([0o500, 0o500, 0o500, 0o711]) {
        set_mode(directory, sealed);
    }

    make_directory_tree_writable(&tree).unwrap();
    for directory in &directories {
        assert_eq!(mode(directory), 0o700, "{}", directory.display());
    }
    assert!(make_directory_tree_writable(&root.path().join("top-link")).is_err());
    assert_eq!(mode(&outside), 0o500);
    assert_eq!(fs::read(outside.join("personal")).unwrap(), b"kept");
    set_mode(&outside, 0o700);
}

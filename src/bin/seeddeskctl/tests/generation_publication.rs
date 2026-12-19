use super::support::{
    write_test_application, write_test_catalog, write_test_desktop, write_test_desktop_with_app,
    write_test_desktop_with_manifest_overrides, write_test_renderer,
    write_test_renderer_with_build_id,
};
use crate::artifacts::filesystem::sync_directory;
use crate::artifacts::probe::{ArtifactProbe, DirectArtifactProbe};
use crate::generation::bundle::{validate_sealed_generation_bundle, BundleRejection};
use crate::generation::canonical::{
    read_canonical_generation_ref, validate_candidate_id, PublicationLocations,
};
use crate::generation::publication::{
    publish_generation_at, publish_generation_to, publish_generation_to_with_probe,
    publish_generation_to_with_sync,
};
use anyhow::Result;
use seeddesk::desktop_protocol::{
    DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA, REPOSITORY_CATALOG_ARTIFACT,
};
use seeddesk::generation_bundle::{
    generation_bundle_content_id, DESKTOP_BUNDLE_ENTRY, RENDERER_BUNDLE_ENTRY,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;

use std::path::{Path, PathBuf};
/// Verifies account-runtime hosts publish to the account layout's catalog and canonical reference
/// read by the broker. Guards against staging in the legacy private root, where `make check` passed
/// but `Super+W` kept activating the prior install.
#[test]
fn an_account_runtime_publishes_where_its_broker_reads() {
    let home = tempfile::tempdir().unwrap();
    let layout =
        seeddesk::locations::RuntimeLocations::for_account(unsafe { libc::geteuid() }, home.path())
            .unwrap();
    let locations = PublicationLocations::of(&layout);
    assert_eq!(
        locations.catalog,
        layout.resolve(seeddesk::locations::GENERATION_CATALOG_DIRECTORY)
    );
    assert_eq!(
        locations.canonical,
        layout.resolve(seeddesk::locations::CANONICAL_GENERATION_PATH)
    );
    for path in [&locations.staged, &locations.catalog, &locations.canonical] {
        assert!(
            path.starts_with(layout.private_root()),
            "{}",
            path.display()
        );
    }

    fs::create_dir_all(&locations.staged).unwrap();
    let desktop = home.path().join("desktop");
    let renderer = home.path().join("renderer");
    write_test_desktop(&desktop, "account-runtime");
    write_test_renderer(&renderer, "account-runtime-renderer");
    let candidate_id =
        publish_generation_at(&locations, &desktop, &renderer, &BTreeMap::new(), true).unwrap();
    assert_eq!(
        read_canonical_generation_ref(&locations.canonical).unwrap(),
        candidate_id
    );
    assert!(locations.catalog.join(&candidate_id).is_dir());
}

/// Holds publication to the shared bundle-name definition also read by the Mutator, which refuses
/// previews with mismatched names so untested generations cannot activate. Guards against the two
/// definitions drifting apart.
#[test]
fn a_published_generation_is_named_by_the_shared_bundle_definition() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    let application = root.path().join("seeddesk-notepad");
    write_test_desktop_with_app(&desktop, "shared-definition", "notepad");
    write_test_renderer(&renderer, "shared-definition-renderer");
    write_test_application(&application, "shared-definition-app");
    let applications = BTreeMap::from([("notepad".to_owned(), application)]);

    let candidate_id = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        false,
    )
    .unwrap();
    let bundle = catalog.join(&candidate_id);
    let published_applications = bundle.join("applications");
    let published = BTreeMap::from([
        (
            REPOSITORY_CATALOG_ARTIFACT.to_owned(),
            published_applications.join(REPOSITORY_CATALOG_ARTIFACT),
        ),
        ("notepad".to_owned(), published_applications.join("notepad")),
    ]);
    assert_eq!(
        generation_bundle_content_id(
            &bundle.join(DESKTOP_BUNDLE_ENTRY),
            &bundle.join(RENDERER_BUNDLE_ENTRY),
            &published,
        )
        .unwrap(),
        candidate_id
    );
    assert_eq!(
        fs::read_dir(&bundle)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "applications".to_owned(),
            DESKTOP_BUNDLE_ENTRY.to_owned(),
            RENDERER_BUNDLE_ENTRY.to_owned(),
        ]),
        "a bundle entry nothing else knows about would rename every generation"
    );
}

#[test]
fn preview_publication_never_moves_the_canonical_reference() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop(&desktop, "preview");
    write_test_renderer(&renderer, "preview-renderer");
    let applications = BTreeMap::new();

    let preview = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        false,
    )
    .unwrap();
    validate_candidate_id(&preview).unwrap();
    assert!(!canonical.exists());
    assert_eq!(
        fs::read(catalog.join(&preview).join("seeddesk-desktop")).unwrap(),
        fs::read(&desktop).unwrap()
    );
    assert_eq!(
        fs::read(catalog.join(&preview).join("seeddesk-renderer")).unwrap(),
        fs::read(&renderer).unwrap()
    );

    write_test_desktop(&desktop, "canonical");
    let canonical_id = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        true,
    )
    .unwrap();
    assert_ne!(preview, canonical_id);
    assert_eq!(
        fs::read_to_string(&canonical).unwrap(),
        format!("{canonical_id}\n")
    );
    assert!(catalog.join(preview).is_dir());

    for entry in fs::read_dir(&catalog).unwrap() {
        let bundle = entry.unwrap().path();
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(
            bundle.join("applications"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
}

#[test]
fn publication_accepts_a_bundle_declaring_a_newer_desktop_api_and_schema() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop_with_manifest_overrides(
        &desktop,
        "future-api",
        DESKTOP_API_VERSION + 1,
        DESKTOP_STATE_SCHEMA + 1,
        "test-build",
    );
    write_test_renderer(&renderer, "future-api-renderer");

    let candidate_id = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
    )
    .unwrap();

    assert!(catalog.join(&candidate_id).is_dir());
}

#[test]
fn publication_rejects_a_manifest_build_identity_mismatch_as_a_bundle_rejection() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop_with_manifest_overrides(
        &desktop,
        "foreign-manifest",
        DESKTOP_API_VERSION,
        DESKTOP_STATE_SCHEMA,
        "another-build",
    );
    write_test_renderer(&renderer, "foreign-manifest-renderer");

    let error = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
    )
    .unwrap_err();

    assert!(
        format!("{error:#}").contains("does not match the executable build"),
        "{error:#}"
    );
    assert!(error.downcast_ref::<BundleRejection>().is_some());
    assert!(fs::read_dir(&catalog).unwrap().next().is_none());

    write_test_desktop(&desktop, "matched-desktop");
    write_test_renderer_with_build_id(
        &renderer,
        "mismatched-manifest",
        "test-build",
        "other-build",
    );
    let error = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("render daemon manifest build"),
        "{error:#}"
    );
    assert!(error.downcast_ref::<BundleRejection>().is_some());

    write_test_renderer_with_build_id(&renderer, "mismatched-build", "other-build", "other-build");
    let error = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("does not match render daemon build"),
        "{error:#}"
    );
    assert!(error.downcast_ref::<BundleRejection>().is_some());
    assert!(fs::read_dir(&catalog).unwrap().next().is_none());
}

#[test]
fn publication_syncs_nested_directories_before_catalog_and_canonical_ref() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop(&desktop, "durable");
    write_test_renderer(&renderer, "durable-renderer");
    let syncs = std::cell::RefCell::new(Vec::<PathBuf>::new());
    let record_sync = |path: &Path| {
        syncs.borrow_mut().push(path.to_path_buf());
        Ok(())
    };

    let candidate_id = publish_generation_to_with_sync(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
        &record_sync,
    )
    .unwrap();
    assert_eq!(
        read_canonical_generation_ref(&canonical).unwrap(),
        candidate_id
    );
    let syncs = syncs.into_inner();
    let applications_index = syncs
        .iter()
        .position(|path| {
            path.file_name().is_some_and(|name| name == "applications")
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name.to_string_lossy().starts_with(".generation-next-"))
        })
        .expect("temporary applications directory was not synced");
    let temporary_bundle = syncs[applications_index].parent().unwrap();
    let bundle_index = syncs
        .iter()
        .enumerate()
        .skip(applications_index + 1)
        .find_map(|(index, path)| (path == temporary_bundle).then_some(index))
        .expect("temporary bundle directory was not synced after applications");
    let catalog_index = syncs
        .iter()
        .enumerate()
        .skip(bundle_index + 1)
        .find_map(|(index, path)| (path == &catalog).then_some(index))
        .expect("catalog was not synced after the bundle rename");
    let canonical_parent_index = syncs
        .iter()
        .enumerate()
        .skip(catalog_index + 1)
        .find_map(|(index, path)| (path == root.path()).then_some(index))
        .expect("canonical reference parent was not synced last");
    assert!(
        applications_index < bundle_index
            && bundle_index < catalog_index
            && catalog_index < canonical_parent_index
    );
}

#[test]
fn publication_probes_only_frozen_transaction_copies() {
    struct FrozenOnlyProbe {
        originals: BTreeSet<PathBuf>,
        seen: std::sync::Mutex<Vec<PathBuf>>,
    }

    impl ArtifactProbe for FrozenOnlyProbe {
        fn output(&self, path: &Path, argument: &str, label: &str, limit: usize) -> Result<String> {
            assert!(!self.originals.contains(path), "probed mutable source path");
            assert!(
                path.ancestors().any(|ancestor| {
                    ancestor
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with(".generation-next-"))
                }),
                "probe path was not inside the frozen transaction: {}",
                path.display()
            );
            self.seen.lock().unwrap().push(path.to_path_buf());
            DirectArtifactProbe.output(path, argument, label, limit)
        }
    }

    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    let application = root.path().join("mutator");
    let catalog_application = root.path().join("app-catalog");
    write_test_desktop_with_app(&desktop, "frozen", "mutator");
    write_test_renderer(&renderer, "frozen-renderer");
    write_test_application(&application, "frozen");
    write_test_catalog(&catalog_application, "test-build", Vec::new());
    let applications = BTreeMap::from([
        (
            REPOSITORY_CATALOG_ARTIFACT.to_owned(),
            catalog_application.clone(),
        ),
        ("mutator".to_owned(), application.clone()),
    ]);
    let probe = FrozenOnlyProbe {
        originals: BTreeSet::from([
            desktop.clone(),
            renderer.clone(),
            application,
            catalog_application,
        ]),
        seen: std::sync::Mutex::new(Vec::new()),
    };
    let candidate_id = publish_generation_to_with_probe(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        false,
        Some("test-build"),
        &probe,
        None,
        &sync_directory,
    )
    .unwrap();
    assert_eq!(probe.seen.lock().unwrap().len(), 7);
    let bundle = catalog.join(candidate_id);
    validate_sealed_generation_bundle(&bundle).unwrap();

    fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        bundle.join("applications"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
}

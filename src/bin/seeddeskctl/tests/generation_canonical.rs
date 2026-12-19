use super::support::{write_test_desktop, write_test_renderer};
use crate::artifacts::probe::ArtifactProbe;
use crate::contract::MAX_BUILD_ID_BYTES;
use crate::generation::canonical::{
    canonical_bundle_identity_at, promote_bundle_to, read_canonical_generation_ref,
    validate_candidate_id, CanonicalBundleIdentity,
};
use crate::generation::publication::{publish_generation_to, publish_generation_to_with_sync};
use anyhow::{bail, Result};
use seeddesk::desktop_protocol::REPOSITORY_CATALOG_ARTIFACT;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[test]
fn canonical_bundle_reports_the_sealed_catalog_build_identity_as_strict_json() {
    struct ExactCanonicalProbe {
        expected_catalog: PathBuf,
        seen: std::sync::atomic::AtomicBool,
    }

    impl ArtifactProbe for ExactCanonicalProbe {
        fn output(&self, path: &Path, argument: &str, label: &str, limit: usize) -> Result<String> {
            assert_eq!(path, self.expected_catalog);
            assert_eq!(argument, "--seeddesk-build-id");
            assert_eq!(label, "canonical repository app catalog");
            assert_eq!(limit, MAX_BUILD_ID_BYTES);
            self.seen.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok("sealed-build-id\n".to_owned())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop(&desktop, "canonical-identity");
    write_test_renderer(&renderer, "canonical-identity-renderer");
    let candidate_id = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
    )
    .unwrap();
    let probe = ExactCanonicalProbe {
        expected_catalog: catalog
            .join(&candidate_id)
            .join("applications")
            .join(REPOSITORY_CATALOG_ARTIFACT),
        seen: std::sync::atomic::AtomicBool::new(false),
    };

    let identity = canonical_bundle_identity_at(&catalog, &canonical, &probe).unwrap();

    assert!(probe.seen.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(identity.candidate_id, candidate_id);
    assert_eq!(identity.build_id, "sealed-build-id");
    let encoded = serde_json::to_string(&identity).unwrap();
    assert_eq!(
        encoded,
        format!(
            r#"{{"candidate_id":"{}","build_id":"sealed-build-id"}}"#,
            identity.candidate_id
        )
    );
    assert_eq!(
        serde_json::from_str::<CanonicalBundleIdentity>(&encoded).unwrap(),
        identity
    );
    assert!(serde_json::from_str::<CanonicalBundleIdentity>(&format!(
        r#"{{"candidate_id":"{}","build_id":"sealed-build-id","unexpected":true}}"#,
        identity.candidate_id
    ))
    .is_err());
}

#[test]
fn canonical_bundle_rejects_an_invalid_catalog_build_identity() {
    struct InvalidBuildProbe;

    impl ArtifactProbe for InvalidBuildProbe {
        fn output(
            &self,
            _path: &Path,
            _argument: &str,
            _label: &str,
            _limit: usize,
        ) -> Result<String> {
            Ok("invalid build identity\n".to_owned())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop(&desktop, "invalid-canonical-identity");
    write_test_renderer(&renderer, "invalid-canonical-identity-renderer");
    publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
    )
    .unwrap();

    let error = canonical_bundle_identity_at(&catalog, &canonical, &InvalidBuildProbe).unwrap_err();
    assert!(
        format!("{error:#}").contains("returned an invalid build identity"),
        "{error:#}"
    );
}

#[test]
fn canonical_ref_is_not_updated_when_catalog_durability_fails() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    write_test_desktop(&desktop, "catalog-sync-failure");
    write_test_renderer(&renderer, "catalog-sync-failure-renderer");
    let catalog_syncs = std::cell::Cell::new(0_u32);
    let fail_published_catalog_sync = |path: &Path| {
        if path == catalog {
            let count = catalog_syncs.get() + 1;
            catalog_syncs.set(count);
            if count == 2 {
                bail!("injected catalog sync failure");
            }
        }
        Ok(())
    };

    assert!(publish_generation_to_with_sync(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &BTreeMap::new(),
        true,
        &fail_published_catalog_sync,
    )
    .is_err());
    assert_eq!(catalog_syncs.get(), 2);
    assert!(!canonical.exists());
}

#[test]
fn candidate_ids_cannot_name_catalog_paths() {
    for unsafe_id in [
        "../canonical",
        "/var/lib/seeddesk/staged/canonical",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "gggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggg",
        "abc123",
        "",
    ] {
        assert!(validate_candidate_id(unsafe_id).is_err(), "{unsafe_id:?}");
    }
    validate_candidate_id("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        .unwrap();
}

#[test]
fn promotion_is_an_exact_canonical_compare_and_swap() {
    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("bundles");
    let canonical = root.path().join("canonical");
    let desktop = root.path().join("desktop");
    let renderer = root.path().join("renderer");
    let applications = BTreeMap::new();
    write_test_desktop(&desktop, "old");
    write_test_renderer(&renderer, "old-renderer");
    let old = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        true,
    )
    .unwrap();
    write_test_desktop(&desktop, "new");
    let new = publish_generation_to(
        &catalog,
        &canonical,
        &desktop,
        &renderer,
        &applications,
        false,
    )
    .unwrap();

    promote_bundle_to(&catalog, &canonical, &new, &old).unwrap();
    assert_eq!(read_canonical_generation_ref(&canonical).unwrap(), new);
    assert!(promote_bundle_to(&catalog, &canonical, &old, &old).is_err());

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

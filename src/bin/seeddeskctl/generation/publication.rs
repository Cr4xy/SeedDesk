use crate::artifacts::filesystem::{
    copy_executables_for_sealing, create_application_directory, sync_directory,
};
#[cfg(test)]
use crate::artifacts::probe::DirectArtifactProbe;
use crate::artifacts::probe::{
    current_artifact_probe, verify_generation_bundle_paths_with_probe, ArtifactProbe,
};
use crate::generation::activation::parse_application_artifacts;
use crate::generation::bundle::{
    discard_generation_bundle, generation_bundle_content_id, publish_content_addressed_bundle,
    seal_generation_bundle, validate_generation_bundle_sizes, BundleRejection,
};
use crate::generation::canonical::{update_canonical_generation_with_sync, PublicationLocations};
use crate::locking::lock_launcher;
use anyhow::{bail, Context, Result};
use seeddesk::desktop_protocol::validate_build_identity;
#[cfg(test)]
use seeddesk::desktop_protocol::{RepositoryCatalog, REPOSITORY_CATALOG_ARTIFACT};
use seeddesk::generation_bundle::{DESKTOP_BUNDLE_ENTRY, RENDERER_BUNDLE_ENTRY};
use seeddesk::lock_diagnostics::CrossProcessLockPurpose;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;
#[derive(Serialize)]
struct PublishedPreview<'a> {
    candidate_id: &'a str,
}
/// Publishes a tested canonical generation for `Super+W` unprivileged: the catalog belongs to the
/// desktop user so builds never escalate to root.
/// `launch` creates the catalog under root-owned parent directories and hands ownership to the
/// desktop user.
pub(crate) fn stage(desktop: &Path, renderer: &Path, applications: &[String]) -> Result<()> {
    // Acquire CatalogLease before the publication lock to match maintenance's release order and
    // avoid conflicts.
    let _source_lease = seeddesk::generation_bundle::lifetime::CatalogLease::current()?;
    let _lock = lock_launcher(CrossProcessLockPurpose::CanonicalBuild)?;
    let application_artifacts = parse_application_artifacts(applications)?;
    let probe = current_artifact_probe(desktop, renderer)?;
    let candidate_id = publish_generation(
        &PublicationLocations::current()?,
        desktop,
        renderer,
        &application_artifacts,
        true,
        None,
        &probe,
        None,
    )?;
    println!("Staged canonical SeedDesk generation {candidate_id}");
    Ok(())
}

/// Publish a tested generation without changing what `Super+W` resolves.
pub(crate) fn publish_preview(
    desktop: &Path,
    renderer: &Path,
    applications: &[String],
    expected_build_id: &str,
) -> Result<()> {
    let _source_lease = seeddesk::generation_bundle::lifetime::CatalogLease::current()?;
    let _lock = lock_launcher(CrossProcessLockPurpose::PreviewGenerationPublish)?;
    validate_build_identity(expected_build_id)?;
    let application_artifacts = parse_application_artifacts(applications)?;
    let probe = current_artifact_probe(desktop, renderer)?;
    let candidate_id = publish_generation(
        &PublicationLocations::current()?,
        desktop,
        renderer,
        &application_artifacts,
        false,
        Some(expected_build_id),
        &probe,
        None,
    )?;
    println!(
        "{}",
        serde_json::to_string(&PublishedPreview {
            candidate_id: &candidate_id,
        })?
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_generation(
    locations: &PublicationLocations,
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
    update_canonical: bool,
    expected_build_id: Option<&str>,
    probe: &impl ArtifactProbe,
    temporary_parent: Option<&Path>,
) -> Result<String> {
    let directory = &locations.staged;
    let staged = directory.display();
    let metadata = fs::symlink_metadata(directory).with_context(|| {
        format!(
            "{staged} does not exist. Repair: run make run-fast once, which installs SeedDesk and creates the staging directory for the desktop user. Verify: test -d {staged}"
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("{staged} is not a real directory; refusing to stage a generation");
    }
    let owner = unsafe { libc::geteuid() };
    if metadata.uid() != owner {
        bail!(
            "{staged} is owned by UID {}, not by the invoking UID {owner}. Repair: run make run-fast from the desktop account so staging belongs to the account that builds generations. Verify: stat -c %u {staged}",
            metadata.uid()
        );
    }
    publish_generation_to_with_probe(
        &locations.catalog,
        &locations.canonical,
        desktop,
        renderer,
        applications,
        update_canonical,
        expected_build_id,
        probe,
        temporary_parent,
        &sync_directory,
    )
}

#[cfg(test)]
pub(crate) fn publish_generation_at(
    locations: &PublicationLocations,
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
    update_canonical: bool,
) -> Result<String> {
    let applications = test_generation_applications(desktop, applications);
    publish_generation(
        locations,
        desktop,
        renderer,
        &applications,
        update_canonical,
        None,
        &DirectArtifactProbe,
        None,
    )
}

#[cfg(test)]
pub(crate) fn publish_generation_to(
    catalog: &Path,
    canonical_ref: &Path,
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
    update_canonical: bool,
) -> Result<String> {
    let applications = test_generation_applications(desktop, applications);
    publish_generation_to_with_probe(
        catalog,
        canonical_ref,
        desktop,
        renderer,
        &applications,
        update_canonical,
        None,
        &DirectArtifactProbe,
        None,
        &sync_directory,
    )
}

#[cfg(test)]
pub(crate) fn publish_generation_to_with_sync(
    catalog: &Path,
    canonical_ref: &Path,
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
    update_canonical: bool,
    sync: &impl Fn(&Path) -> Result<()>,
) -> Result<String> {
    let applications = test_generation_applications(desktop, applications);
    publish_generation_to_with_probe(
        catalog,
        canonical_ref,
        desktop,
        renderer,
        &applications,
        update_canonical,
        None,
        &DirectArtifactProbe,
        None,
        sync,
    )
}

#[cfg(test)]
fn test_generation_applications(
    desktop: &Path,
    applications: &BTreeMap<String, PathBuf>,
) -> BTreeMap<String, PathBuf> {
    let mut applications = applications.clone();
    applications
        .entry(REPOSITORY_CATALOG_ARTIFACT.to_owned())
        .or_insert_with(|| {
            let path = desktop.with_extension("app-catalog");
            let catalog = serde_json::to_string(&RepositoryCatalog {
                schema: seeddesk::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
                build_id: "test-build".to_owned(),
                applications: Vec::new(),
            })
            .unwrap();
            assert!(!catalog.contains('\''));
            seeddesk_atomic_file::write(
                &path,
                format!(
                    "#!/bin/sh\ncase \"$1\" in\n  --seeddesk-build-id) printf '%s\\n' 'test-build' ;;\n  --seeddesk-app-catalog) printf '%s\\n' '{catalog}' ;;\n  *) exit 2 ;;\nesac\n"
                ),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        });
    applications
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_generation_to_with_probe(
    catalog: &Path,
    canonical_ref: &Path,
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
    update_canonical: bool,
    expected_build_id: Option<&str>,
    probe: &impl ArtifactProbe,
    temporary_parent: Option<&Path>,
    sync: &impl Fn(&Path) -> Result<()>,
) -> Result<String> {
    validate_generation_bundle_sizes(desktop, renderer, applications)?;
    prepare_generation_catalog(catalog, sync)?;

    let transaction = Uuid::new_v4();
    let temporary_parent = temporary_parent.unwrap_or(catalog);
    let temporary_bundle = temporary_parent.join(format!(".generation-next-{transaction}"));
    let publish_result = (|| -> Result<String> {
        fs::create_dir(&temporary_bundle).with_context(|| {
            format!(
                "create temporary generation bundle {}",
                temporary_bundle.display()
            )
        })?;
        // Mode 0711 keeps dirs traversable when root probes drop to the desktop UID.
        fs::set_permissions(&temporary_bundle, fs::Permissions::from_mode(0o711))?;
        let temporary_applications = temporary_bundle.join("applications");
        create_application_directory(&temporary_applications, 0o711)?;
        let copies = applications
            .iter()
            .map(|(artifact, source)| (source.clone(), temporary_applications.join(artifact)))
            .chain([
                (
                    desktop.to_path_buf(),
                    temporary_bundle.join(DESKTOP_BUNDLE_ENTRY),
                ),
                (
                    renderer.to_path_buf(),
                    temporary_bundle.join(RENDERER_BUNDLE_ENTRY),
                ),
            ])
            .collect::<Vec<_>>();
        copy_executables_for_sealing(&copies, 0o755)?;
        let copied_applications = applications
            .keys()
            .map(|artifact| (artifact.clone(), temporary_applications.join(artifact)))
            .collect::<BTreeMap<_, _>>();
        verify_generation_bundle_paths_with_probe(
            &temporary_bundle.join(DESKTOP_BUNDLE_ENTRY),
            &temporary_bundle.join(RENDERER_BUNDLE_ENTRY),
            &copied_applications,
            expected_build_id,
            probe,
        )
        .context("verify the frozen copied generation bundle before publication")
        .context(BundleRejection)?;
        let candidate_id = generation_bundle_content_id(&temporary_bundle)?;
        let final_bundle = catalog.join(&candidate_id);
        seal_generation_bundle(&temporary_bundle, applications)?;
        // The seal syncs every file's data and final mode. The child
        // directory must reach disk before its parent bundle, and both must be
        // durable before the catalog rename can publish their name.
        sync(&temporary_applications)?;
        sync(&temporary_bundle)?;
        publish_content_addressed_bundle(&temporary_bundle, &final_bundle, &candidate_id)?;
        sync(catalog)?;
        if temporary_parent != catalog {
            sync(temporary_parent)?;
        }
        if update_canonical {
            update_canonical_generation_with_sync(canonical_ref, &candidate_id, sync)?;
        }
        Ok(candidate_id)
    })();
    if publish_result.is_err() && temporary_bundle.exists() {
        let _ = discard_generation_bundle(&temporary_bundle);
    }
    publish_result
}

pub(crate) fn prepare_generation_catalog(
    catalog: &Path,
    sync: &impl Fn(&Path) -> Result<()>,
) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(catalog) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!(
                "generation catalog {} is not a real directory",
                catalog.display()
            );
        }
    } else {
        fs::create_dir(catalog)
            .with_context(|| format!("create generation catalog {}", catalog.display()))?;
        fs::set_permissions(catalog, fs::Permissions::from_mode(0o700))?;
        sync(catalog)?;
        sync(
            catalog
                .parent()
                .context("generation catalog has no parent directory")?,
        )?;
    }
    Ok(())
}

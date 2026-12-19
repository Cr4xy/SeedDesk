use crate::artifacts::filesystem::sync_directory;
use crate::artifacts::probe::{current_sealed_artifact_probe, generation_build_id, ArtifactProbe};
use crate::generation::bundle::{generation_bundle_content_id, validate_sealed_generation_bundle};
use crate::generation::protocol::validate_opaque_request_id;
use crate::locking::lock_launcher;
use anyhow::{bail, Context, Result};
use seeddesk::desktop_protocol::REPOSITORY_CATALOG_ARTIFACT;
use seeddesk::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::fs;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;
pub(crate) const STAGED_DIRECTORY: &str = seeddesk::locations::STAGED_DIRECTORY;
pub(crate) const GENERATION_CATALOG_DIRECTORY: &str =
    seeddesk::locations::GENERATION_CATALOG_DIRECTORY;
pub(crate) const CANONICAL_GENERATION_PATH: &str = seeddesk::locations::CANONICAL_GENERATION_PATH;
/// Locations where generations are published for `Super+W` (private root before switching to
/// account runtime, account runtime after).
/// The broker receives these same resolved paths so publications land exactly where `Super+W`
/// looks.
pub(crate) struct PublicationLocations {
    pub(crate) staged: PathBuf,
    pub(crate) catalog: PathBuf,
    pub(crate) canonical: PathBuf,
}

impl PublicationLocations {
    pub(crate) fn current() -> Result<Self> {
        Ok(Self::of(
            &seeddesk::locations::RuntimeLocations::from_session_or_host()?,
        ))
    }

    pub(crate) fn of(layout: &seeddesk::locations::RuntimeLocations) -> Self {
        Self {
            staged: layout.resolve(STAGED_DIRECTORY),
            catalog: layout.resolve(GENERATION_CATALOG_DIRECTORY),
            canonical: layout.resolve(CANONICAL_GENERATION_PATH),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanonicalBundleIdentity {
    pub(crate) candidate_id: String,
    pub(crate) build_id: String,
}

#[derive(Serialize)]
struct PromotedBundle<'a> {
    candidate_id: &'a str,
    previous_candidate_id: &'a str,
}
fn update_canonical_generation(canonical_ref: &Path, candidate_id: &str) -> Result<()> {
    update_canonical_generation_with_sync(canonical_ref, candidate_id, &sync_directory)
}

pub(crate) fn update_canonical_generation_with_sync(
    canonical_ref: &Path,
    candidate_id: &str,
    sync: &impl Fn(&Path) -> Result<()>,
) -> Result<()> {
    validate_candidate_id(candidate_id)?;
    let parent = canonical_ref
        .parent()
        .context("canonical generation reference has no parent")?;
    let temporary_ref = parent.join(format!(".canonical.next-{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary_ref)
        .context("create temporary canonical generation reference")?;
    writeln!(file, "{candidate_id}")?;
    file.sync_all()?;
    drop(file);
    if let Err(error) = fs::rename(&temporary_ref, canonical_ref) {
        let _ = fs::remove_file(&temporary_ref);
        return Err(error).context("atomically update canonical generation reference");
    }
    sync(parent)?;
    Ok(())
}

pub(crate) fn validate_candidate_id(candidate_id: &str) -> Result<()> {
    validate_opaque_request_id("candidate ID", candidate_id)
}

pub(crate) fn canonical_bundle() -> Result<()> {
    let _source_lease = seeddesk::generation_bundle::lifetime::CatalogLease::current()?;
    let _lock = lock_launcher(CrossProcessLockPurpose::CanonicalBundleInspect)?;
    let probe = current_sealed_artifact_probe()?;
    let locations = PublicationLocations::current()?;
    let identity = canonical_bundle_identity_at(&locations.catalog, &locations.canonical, &probe)?;
    println!("{}", serde_json::to_string(&identity)?);
    Ok(())
}

pub(crate) fn canonical_bundle_identity_at(
    catalog: &Path,
    canonical_ref: &Path,
    probe: &impl ArtifactProbe,
) -> Result<CanonicalBundleIdentity> {
    let candidate_id = read_canonical_generation_ref(canonical_ref)?;
    validate_published_candidate_at(catalog, &candidate_id)?;
    let app_catalog = catalog
        .join(&candidate_id)
        .join("applications")
        .join(REPOSITORY_CATALOG_ARTIFACT);
    let build_id = generation_build_id(probe, &app_catalog, "canonical repository app catalog")?;
    Ok(CanonicalBundleIdentity {
        candidate_id,
        build_id,
    })
}

pub(crate) fn promote_bundle(candidate_id: &str, expected_canonical_id: &str) -> Result<()> {
    let _source_lease = seeddesk::generation_bundle::lifetime::CatalogLease::current()?;
    let _lock = lock_launcher(CrossProcessLockPurpose::CanonicalBundlePromote)?;
    let locations = PublicationLocations::current()?;
    promote_bundle_to(
        &locations.catalog,
        &locations.canonical,
        candidate_id,
        expected_canonical_id,
    )?;
    println!(
        "{}",
        serde_json::to_string(&PromotedBundle {
            candidate_id,
            previous_candidate_id: expected_canonical_id,
        })?
    );
    Ok(())
}

pub(crate) fn promote_bundle_to(
    catalog: &Path,
    canonical_ref: &Path,
    candidate_id: &str,
    expected_canonical_id: &str,
) -> Result<()> {
    validate_candidate_id(candidate_id)?;
    validate_candidate_id(expected_canonical_id)?;
    validate_published_candidate_at(catalog, candidate_id)?;
    validate_published_candidate_at(catalog, expected_canonical_id)?;
    let actual = read_canonical_generation_ref(canonical_ref)?;
    if actual != expected_canonical_id {
        bail!(
            "canonical generation changed from expected {expected_canonical_id} to {actual}; refusing promotion"
        );
    }
    update_canonical_generation(canonical_ref, candidate_id)?;
    Ok(())
}

pub(crate) fn validate_published_candidate_at(catalog: &Path, candidate_id: &str) -> Result<()> {
    validate_candidate_id(candidate_id)?;
    let bundle = catalog.join(candidate_id);
    let actual = generation_bundle_content_id(&bundle)?;
    if actual != candidate_id {
        bail!(
            "published generation {candidate_id} contains bytes with content ID {actual}; rebuild and republish it"
        );
    }
    // Publication probes the exact frozen bytes before their content-addressed
    // rename. A matching content ID proves these are still those bytes; running
    // a mutable catalog executable again would only add another attack surface.
    validate_sealed_generation_bundle(&bundle)?;
    Ok(())
}

/// The initial generation an earlier launch installed and then set aside,
/// whose files this launch moves back where they are unchanged.
pub(crate) fn read_canonical_generation_ref(path: &Path) -> Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open canonical generation reference {}", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != 65 {
        bail!(
            "canonical generation reference {} is not an exact content ID file",
            path.display()
        );
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .with_context(|| format!("read canonical generation reference {}", path.display()))?;
    let candidate_id = contents
        .strip_suffix('\n')
        .context("canonical generation reference has no newline terminator")?;
    validate_candidate_id(candidate_id)?;
    Ok(candidate_id.to_owned())
}

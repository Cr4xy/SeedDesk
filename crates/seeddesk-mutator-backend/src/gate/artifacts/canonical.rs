//! Canonical proof inheritance, VM baselines, and app-only composition.

use crate::command_stdout_with_timeout_and_descriptors;
use crate::gate::artifacts::protected::{ProtectedArtifactDirectory, BUILD_PROOF_RECEIPT_NAME};
use crate::gate::artifacts::receipts::{
    clear_protected_build_path, persist_protected_build, read_build_receipt_file,
    restore_protected_build, validate_protected_artifacts,
};
use crate::gate::artifacts::types::BuildReceipt;
use crate::vm_controller;
use crate::AuxiliaryDescriptors;
use crate::ChatWorkspace;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::repository_apps::{PreviewScope, APP_PREVIEW_CATALOG_RELATIVE};
use seeddesk_core::{
    canonical_build::CanonicalBuildProof,
    desktop_protocol::{
        validate_repository_catalog, RepositoryCatalog, MAX_PROTOCOL_MESSAGE_BYTES,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::Command,
    sync::Arc,
    time::Duration,
};

#[cfg(any(test, feature = "test-support"))]
pub const MERGE_MANAGER_INTEGRATION_WORKTREE: &str = "merge-manager/integration-worktree";
pub const BASELINE_CATALOG_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Where `make vm-build` of an app-only range leaves its changed applications'
/// catalog (`LAB_CATALOG_TARGET` in `scripts/app_catalog.py`): beside, never
/// over, the catalog an accepted registry preview hands to Try.
pub const VM_LAB_APP_CATALOG_RELATIVE: &str =
    "target/seeddesk-app-lab-catalog/seeddesk-app-catalog/catalog.json";

/// Staging root for opened asset-repository apps built by make vm-build (must match
/// REPOSITORY_LAB_TARGET in scripts/test_job_gate.py): payloads under release/ and per-build
/// catalogs under seeddesk-app-preview-catalog/builds/.
pub const VM_LAB_REPOSITORY_APPS_RELATIVE: &str = "target/seeddesk-app-lab-repositories";

/// How the broker names those apps to `make vm-build`
/// (`LAB_REPOSITORY_APPS_ENVIRONMENT` in `scripts/test_job_gate.py`).
pub const VM_BUILD_REPOSITORY_APPS_ENV: &str = "SEEDDESK_VM_BUILD_REPOSITORY_APPS";

pub fn owned_real_directory_is_present(path: &Path, label: &str) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {label} {}", path.display()))
        }
    };
    ensure!(
        !metadata.file_type().is_symlink()
            && metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() },
        "{label} {} must be a real directory owned by this user",
        path.display()
    );
    Ok(true)
}

pub fn freeze_retained_canonical_build(
    workspace: &ChatWorkspace,
    retained: &CanonicalBuildProof,
) -> Result<ProtectedArtifactDirectory> {
    let protected = ProtectedArtifactDirectory::create(workspace.build_proof_path.clone())?;
    for (name, artifact) in retained.artifact_paths()? {
        protected
            .link_immutable(&name, &artifact, Some(&workspace.common_git_directory))
            .with_context(|| format!("inherit retained canonical release output {name:?}"))?;
    }
    protected
        .descriptor
        .sync_all()
        .context("sync inherited retained canonical release outputs")?;
    Ok(protected)
}

/// Seeds an untouched chat from an immutable commit-keyed canonical proof under the baseline
/// store's rwlock (safe to copy even after canonical HEAD advances); Ok(None) is normal when
/// missing, dirty, or already seeded. Never inherits run-fast/restart runtimes—even with matching
/// bytes—because that would grant unvalidated acceptance.
pub fn inherit_canonical_build(workspace: &ChatWorkspace) -> Result<Option<BuildReceipt>> {
    if fs::symlink_metadata(&workspace.build_proof_path).is_ok() {
        return Ok(None);
    }

    let git = workspace.chat_git()?;
    let workspace_head = git.head()?;
    let workspace_head = workspace_head.as_str();

    let workspace_status = git.stdout(
        git.tree()
            .status(&["--porcelain=v1", "--untracked-files=all"]),
        "verify chat cleanliness for canonical build inheritance",
    )?;
    if !workspace_status.trim().is_empty() {
        return Ok(None);
    }

    if let Some(retained) =
        CanonicalBuildProof::open(&workspace.common_git_directory, workspace_head)
            .context("open retained complete canonical build")?
            .filter(|retained| retained.acceptance().is_gated())
    {
        ensure!(
            retained.head_oid() == workspace_head,
            "retained canonical build proof named the wrong commit"
        );
        let protected = freeze_retained_canonical_build(workspace, &retained)?;
        let workspace_head_after = git.head()?;
        let workspace_status_after = git.stdout(
            git.tree()
                .status(&["--porcelain=v1", "--untracked-files=all"]),
            "recheck chat cleanliness after retained canonical build inheritance",
        )?;
        ensure!(
            workspace_head_after == workspace_head && workspace_status_after.trim().is_empty(),
            "chat source changed while its retained canonical build was inherited"
        );
        let scope = retained
            .gated_scope()
            .context("an inherited canonical build must name the gate that accepted it")?
            .clone();
        let receipt = if retained.runtime_head_oid() == workspace_head {
            BuildReceipt::gated(workspace_head, scope)
        } else {
            BuildReceipt::documentation(workspace_head, retained.runtime_head_oid())
        };
        persist_protected_build(&protected, &receipt)
            .context("persist the retained canonical build for the chat")?;
        return Ok(Some(receipt));
    }

    Ok(None)
}

pub(in crate::gate) fn copy_protected_executables(
    source: &ProtectedArtifactDirectory,
    destination: &ProtectedArtifactDirectory,
    omitted: &BTreeSet<OsString>,
) -> Result<()> {
    copy_protected_executables_with_identity(source, destination, omitted, None)
}

fn copy_protected_executables_with_identity(
    source: &ProtectedArtifactDirectory,
    destination: &ProtectedArtifactDirectory,
    omitted: &BTreeSet<OsString>,
    identity: Option<(&str, &str)>,
) -> Result<()> {
    for entry in fs::read_dir(source.pinned_path())? {
        let entry = entry?;
        let name = entry.file_name();
        if name == OsStr::new(BUILD_PROOF_RECEIPT_NAME)
            || name == OsStr::new(crate::gate::theme_preview::RETAINED)
            || name
                .to_str()
                .is_some_and(|name| name.starts_with(super::protected::APP_PREVIEW_PREFIX))
            || omitted.contains(&name)
        {
            continue;
        }
        if let Some((expected, replacement)) = identity {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(entry.path())?;
            if seeddesk_core::build_identity::stamped_build_id_of(&file)?.is_some() {
                destination
                    .store_restamped(&name, &entry.path(), expected, replacement)
                    .with_context(|| format!("stamp composed runtime artifact {name:?}"))?;
                continue;
            }
        }
        destination
            .link_immutable(&name, &entry.path(), None)
            .with_context(|| format!("copy protected runtime artifact {name:?}"))?;
    }
    Ok(())
}

/// Copies the canonical runtime separately from the inherited build proof because the proof is
/// revoked before the chat's first gate, whereas this baseline survives canonical-proof pruning to
/// compose later accepted app-only builds.
pub fn seed_vm_baseline_from_inherited_build(
    workspace: &ChatWorkspace,
) -> Result<Option<BuildReceipt>> {
    match restore_vm_baseline(workspace) {
        Ok(Some(_)) => return Ok(None),
        Ok(None) => {}
        Err(_) => clear_vm_baseline(workspace)?,
    }
    let Some((receipt, inherited)) = restore_protected_build(workspace)? else {
        return Ok(None);
    };
    let assessment = workspace.inspect()?;
    if assessment.dirty || assessment.head_oid != receipt.head_oid {
        return Ok(None);
    }
    vm_controller::artifact_names(&inherited.pinned_path())
        .context("validate inherited canonical runtime before copying its VM baseline")?;

    let baseline = ProtectedArtifactDirectory::create(workspace.vm_baseline_path.clone())?;
    copy_protected_executables(&inherited, &baseline, &BTreeSet::new())?;
    persist_protected_build(&baseline, &receipt)?;
    vm_controller::artifact_names(&baseline.pinned_path())
        .context("validate copied canonical VM baseline")?;
    Ok(Some(receipt))
}

pub fn restore_vm_baseline(
    workspace: &ChatWorkspace,
) -> Result<Option<(BuildReceipt, Arc<ProtectedArtifactDirectory>)>> {
    match fs::symlink_metadata(&workspace.vm_baseline_path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            bail!("durable Mutator VM baseline is not a real directory")
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect durable Mutator VM baseline"),
    }
    let protected = Arc::new(ProtectedArtifactDirectory::open(
        &workspace.vm_baseline_path,
    )?);
    let receipt_path = protected.pinned_path().join(BUILD_PROOF_RECEIPT_NAME);
    let receipt = read_build_receipt_file(&receipt_path, "durable Mutator VM baseline receipt")?;
    validate_protected_artifacts(&protected, true)?;
    vm_controller::artifact_names(&protected.pinned_path())?;
    protected.keep_across_restarts();
    Ok(Some((receipt, protected)))
}

pub fn clear_vm_baseline(workspace: &ChatWorkspace) -> Result<()> {
    let store = workspace
        .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Baseline)?;
    if workspace.vm_baseline_path.parent() != Some(store.as_path())
        || workspace.vm_baseline_path.file_name() != Some(OsStr::new(&workspace.identity))
    {
        bail!("durable Mutator VM baseline path is outside its trusted store");
    }
    clear_protected_build_path(&store, &workspace.identity)
}

fn read_repository_catalog_at(path: &Path, label: &str) -> Result<RepositoryCatalog> {
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {label} {}", path.display()))?;
    let metadata = input.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_PROTOCOL_MESSAGE_BYTES as u64,
        "{label} is not a bounded regular file"
    );
    let mut encoded = Vec::new();
    Read::by_ref(&mut input)
        .take((MAX_PROTOCOL_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut encoded)?;
    ensure!(
        encoded.len() <= MAX_PROTOCOL_MESSAGE_BYTES,
        "{label} exceeds the repository-catalog protocol limit"
    );
    let catalog: RepositoryCatalog =
        serde_json::from_slice(&encoded).with_context(|| format!("decode {label}"))?;
    validate_repository_catalog(&catalog).with_context(|| format!("validate {label}"))?;
    Ok(catalog)
}

pub(in crate::gate) fn read_baseline_repository_catalog(
    baseline: &ProtectedArtifactDirectory,
) -> Result<RepositoryCatalog> {
    read_baseline_repository_catalog_with_timeout(baseline, BASELINE_CATALOG_QUERY_TIMEOUT)
}

pub(in crate::gate) fn read_baseline_repository_catalog_with_timeout(
    baseline: &ProtectedArtifactDirectory,
    timeout: Duration,
) -> Result<RepositoryCatalog> {
    let executable = baseline.inherited_publication_path("seeddesk-app-catalog");
    let output = command_stdout_with_timeout_and_descriptors(
        Command::new(&executable).arg("--seeddesk-app-catalog"),
        "read copied canonical repository app catalog",
        timeout,
        AuxiliaryDescriptors::opened(&[baseline.inherited()]),
    )?;
    ensure!(
        output.len() <= MAX_PROTOCOL_MESSAGE_BYTES,
        "copied canonical repository app catalog exceeds its protocol limit"
    );
    let catalog: RepositoryCatalog =
        serde_json::from_str(&output).context("decode copied canonical repository app catalog")?;
    validate_repository_catalog(&catalog)
        .context("validate copied canonical repository app catalog")?;
    Ok(catalog)
}

/// Composes the copied canonical baseline with the gate-passed app delta into a full VM proof;
/// returns false only for older chats lacking a copied baseline (rolling-upgrade fallback to
/// receipt-only acceptance).
pub(in crate::gate) fn compose_app_only_vm_proof(
    workspace: &ChatWorkspace,
    proof: &ProtectedArtifactDirectory,
    expected_head: &str,
    expected_preview: &PreviewScope,
) -> Result<bool> {
    compose_app_delta_over_baseline(
        workspace,
        proof,
        expected_head,
        expected_preview,
        APP_PREVIEW_CATALOG_RELATIVE,
    )
}

/// Uses the same range/preview rule as compose_app_only_vm_proof to choose a baseline-composed
/// preview vs PreviewScope::Bundle; unanswerable classification only forfeits the shortcut so make
/// vm-build is never refused.
pub fn vm_lab_composition(
    workspace: &ChatWorkspace,
    assessment: &crate::WorkspaceAssessment,
) -> PreviewScope {
    let Ok(preview) = crate::chat_preview_scope_of(workspace, assessment) else {
        return PreviewScope::Bundle;
    };
    if preview == PreviewScope::Bundle {
        return PreviewScope::Bundle;
    }
    match restore_vm_baseline(workspace) {
        Ok(Some((baseline_receipt, _)))
            if crate::preview_since(workspace, &baseline_receipt.head_oid)
                .is_ok_and(|since| since == preview) =>
        {
            preview
        }
        _ => PreviewScope::Bundle,
    }
}

/// Composes a diagnostic VM bundle for expected_head over the copied canonical baseline (using make
/// vm-build's staged payloads/catalog, or just the baseline for documentation-only changes);
/// returns false if the baseline no longer fits.
pub(in crate::gate) fn compose_vm_lab_over_baseline(
    workspace: &ChatWorkspace,
    lab: &ProtectedArtifactDirectory,
    expected_head: &str,
    composition: &PreviewScope,
) -> Result<bool> {
    match composition {
        PreviewScope::Registry { .. } => compose_app_delta_over_baseline(
            workspace,
            lab,
            expected_head,
            composition,
            VM_LAB_APP_CATALOG_RELATIVE,
        ),
        PreviewScope::Documentation => {
            Ok(carry_baseline_over_documentation(workspace, lab)?.is_some())
        }
        PreviewScope::Bundle => {
            bail!("a complete runtime is frozen from its build, never composed over a baseline")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabRepositoryApps {
    pub repository: String,
    pub head_oid: String,
    pub application_ids: Vec<String>,
}

/// Collects each opened asset repository's full app set (not just changed apps) at its worktree
/// HEAD; refuses uncommitted changes so bundles map to exact commits, and omits branches with no
/// commit yet.
pub fn lab_repository_apps(app_work: &[crate::AppWorktreeWork]) -> Result<Vec<LabRepositoryApps>> {
    let mut repositories = Vec::new();
    for work in app_work {
        ensure!(
            !work.uncommitted,
            "a VM lab bundle carries the apps of the asset repository {} at its worktree's exact commit; commit the intended work there first",
            work.repository
        );
        let Some(head_oid) = &work.head_oid else {
            continue;
        };
        let application_ids = seeddesk_core::repository_apps::repository_application_ids(
            &work.path,
        )
        .with_context(|| format!("list the apps of the asset repository {}", work.repository))?;
        if application_ids.is_empty() {
            continue;
        }
        repositories.push(LabRepositoryApps {
            repository: work.repository.clone(),
            head_oid: head_oid.clone(),
            application_ids,
        });
    }
    Ok(repositories)
}

/// Overlays staged repository apps onto the VM lab bundle, restamping each payload with the
/// bundle's build identity (overriding matching SeedDesk app IDs) so the VM sees one coherent
/// build. Leaves fault-instrumented twins untouched and never affects gate acceptance, Try
/// previews, or canonical.
pub(in crate::gate) fn lay_repository_apps_over_vm_lab(
    workspace_path: &Path,
    lab: &ProtectedArtifactDirectory,
    repositories: &[LabRepositoryApps],
) -> Result<()> {
    lay_repository_apps_over_vm_lab_with_timeout(
        workspace_path,
        lab,
        repositories,
        BASELINE_CATALOG_QUERY_TIMEOUT,
    )
}

pub(in crate::gate) fn lay_repository_apps_over_vm_lab_with_timeout(
    workspace_path: &Path,
    lab: &ProtectedArtifactDirectory,
    repositories: &[LabRepositoryApps],
    timeout: Duration,
) -> Result<()> {
    let requested = repositories
        .iter()
        .flat_map(|repository| repository.application_ids.iter().cloned())
        .collect::<BTreeSet<_>>();
    if requested.is_empty() {
        return Ok(());
    }
    let staged = workspace_path.join(VM_LAB_REPOSITORY_APPS_RELATIVE);
    // One catalog per repository commit, as the build staged them. Two
    // repositories offering one identifier stage it once, from the one the
    // person's list puts first, so the apps are compared as one set.
    let mut builds = BTreeMap::new();
    for repository in repositories {
        let path = staged
            .join("seeddesk-app-preview-catalog/builds")
            .join(format!("{}.json", repository.head_oid));
        let label = format!(
            "the staged apps of the asset repository {}",
            repository.repository
        );
        let catalog = read_repository_catalog_at(&path, &label)?;
        ensure!(
            catalog.build_id == repository.head_oid,
            "{label} name build {}, not its worktree's commit {}",
            catalog.build_id,
            repository.head_oid
        );
        builds.insert(repository.head_oid.clone(), catalog);
    }
    let mut additions = BTreeMap::new();
    for catalog in builds.values() {
        for application in &catalog.applications {
            ensure!(
                additions
                    .insert(
                        application.id.clone(),
                        (catalog.build_id.clone(), application.clone())
                    )
                    .is_none(),
                "the asset repositories' staged catalogs name the app {:?} twice",
                application.id
            );
        }
    }
    let staged_ids = additions.keys().cloned().collect::<BTreeSet<_>>();
    if staged_ids != requested {
        let missing = requested
            .difference(&staged_ids)
            .cloned()
            .collect::<Vec<_>>();
        let unexpected = staged_ids
            .difference(&requested)
            .cloned()
            .collect::<Vec<_>>();
        bail!(
            "the asset repositories' apps staged for this VM bundle are not the ones their worktrees hold (not staged: {}; not asked for: {})",
            if missing.is_empty() { "none".to_owned() } else { missing.join(", ") },
            if unexpected.is_empty() { "none".to_owned() } else { unexpected.join(", ") }
        );
    }

    let bundle = read_baseline_repository_catalog_with_timeout(lab, timeout)
        .context("read the VM lab bundle's application catalog")?;
    for (identifier, (build_id, _)) in &additions {
        let name = OsString::from(format!("seeddesk-app-{identifier}"));
        lab.remove(&name)?;
        lab.store_release_restamped(
            &name,
            &staged.join("release").join(&name),
            build_id,
            &bundle.build_id,
        )
        .with_context(|| {
            format!("carry the asset repository app {identifier:?} into the VM bundle")
        })?;
    }
    let mut applications = bundle
        .applications
        .into_iter()
        .filter(|application| !additions.contains_key(&application.id))
        .map(|application| (application.id.clone(), application))
        .collect::<BTreeMap<_, _>>();
    applications.extend(
        additions
            .into_iter()
            .map(|(identifier, (_, application))| (identifier, application)),
    );
    let mut applications = applications.into_values().collect::<Vec<_>>();
    applications.sort_by_cached_key(|application| {
        (application.title.to_lowercase(), application.id.clone())
    });
    let catalog = RepositoryCatalog {
        schema: bundle.schema,
        build_id: bundle.build_id,
        applications,
    };
    validate_repository_catalog(&catalog)
        .context("validate the VM bundle's catalog with the asset repositories' apps")?;
    let catalog_name = OsStr::new("seeddesk-app-catalog");
    lab.remove(catalog_name)?;
    lab.store_bytes(
        catalog_name,
        &seeddesk_core::canonical_build::repository_catalog_executable_bytes(&catalog)?,
    )?;
    lab.descriptor.sync_all()?;
    Ok(())
}

/// Copy the chat's canonical runtime into `destination` when nothing but
/// documentation changed since it, and answer the commit that runtime was
/// built from; `None` when there is no such runtime to carry over.
pub(in crate::gate) fn carry_baseline_over_documentation(
    workspace: &ChatWorkspace,
    destination: &ProtectedArtifactDirectory,
) -> Result<Option<String>> {
    let Some((baseline_receipt, baseline)) = restore_vm_baseline(workspace)? else {
        return Ok(None);
    };
    let baseline_delta = crate::preview_since(workspace, &baseline_receipt.head_oid);
    if !baseline_delta
        .as_ref()
        .is_ok_and(PreviewScope::is_documentation)
        || vm_controller::artifact_names(&baseline.pinned_path()).is_err()
    {
        return Ok(None);
    }
    copy_protected_executables(&baseline, destination, &BTreeSet::new())?;
    Ok(Some(baseline_receipt.runtime_head_oid))
}

fn compose_app_delta_over_baseline(
    workspace: &ChatWorkspace,
    proof: &ProtectedArtifactDirectory,
    expected_head: &str,
    expected_preview: &PreviewScope,
    delta_catalog_relative: &str,
) -> Result<bool> {
    let Some((baseline_receipt, baseline)) = restore_vm_baseline(workspace)? else {
        return Ok(false);
    };
    // Everything between the copied baseline and this revision has to be the
    // same registry preview, or composing only these applications over the
    // baseline would leave out something else that changed.
    let baseline_delta = match crate::preview_since(workspace, &baseline_receipt.head_oid) {
        Ok(preview) => preview,
        Err(_) => return Ok(false),
    };
    if &baseline_delta != expected_preview {
        return Ok(false);
    }
    let PreviewScope::Registry {
        application_ids, ..
    } = expected_preview
    else {
        bail!("only a registry preview's proof can be composed over a VM baseline");
    };
    let affected = application_ids.iter().cloned().collect::<BTreeSet<_>>();

    let baseline_catalog = read_baseline_repository_catalog(&baseline)?;
    ensure!(
        baseline_catalog.build_id == baseline_receipt.runtime_head_oid,
        "copied canonical catalog does not name its VM baseline revision"
    );
    let delta_catalog_path = workspace.path.join(delta_catalog_relative);
    let delta_catalog =
        read_repository_catalog_at(&delta_catalog_path, "changed applications' catalog")?;
    ensure!(
        delta_catalog.build_id == expected_head,
        "the changed applications' catalog does not name the exact revision built"
    );

    let replacements = delta_catalog
        .applications
        .iter()
        .map(|application| (application.id.clone(), application.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut current_payloads = BTreeMap::new();
    for identifier in &affected {
        let manifest = seeddesk_core::repository_apps::applications_directory(&workspace.path)
            .join(identifier)
            .join("seeddesk-app.toml");
        match fs::symlink_metadata(&manifest) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                let artifact = workspace
                    .path
                    .join("target/release")
                    .join(format!("seeddesk-app-{identifier}"));
                current_payloads.insert(identifier.clone(), artifact);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => bail!("changed application {identifier:?} has an unsafe manifest"),
            Err(error) => return Err(error).context("inspect changed application manifest"),
        }
    }
    ensure!(
        replacements.keys().collect::<BTreeSet<_>>()
            == current_payloads.keys().collect::<BTreeSet<_>>(),
        "the changed applications' catalog and payloads name different applications"
    );

    let mut applications = baseline_catalog
        .applications
        .into_iter()
        .filter(|application| !affected.contains(&application.id))
        .map(|application| (application.id.clone(), application))
        .collect::<BTreeMap<_, _>>();
    applications.extend(replacements);
    let mut applications = applications.into_values().collect::<Vec<_>>();
    applications.sort_by_cached_key(|application| {
        (application.title.to_lowercase(), application.id.clone())
    });
    let catalog = RepositoryCatalog {
        schema: delta_catalog.schema,
        build_id: expected_head.to_owned(),
        applications,
    };
    validate_repository_catalog(&catalog).context("validate composed repository app catalog")?;

    let mut omitted = affected
        .iter()
        .map(|identifier| OsString::from(format!("seeddesk-app-{identifier}")))
        .collect::<BTreeSet<_>>();
    omitted.insert(OsString::from("seeddesk-app-catalog"));
    // A VM installs one coherent build. The retained baseline is immutable,
    // so restamp private copies of its executables; only changed apps compile.
    // Executables without SeedDesk slots can still share their baseline inode.
    copy_protected_executables_with_identity(
        &baseline,
        proof,
        &omitted,
        Some((&baseline_receipt.runtime_head_oid, expected_head)),
    )?;
    for (identifier, artifact) in current_payloads {
        let name = format!("seeddesk-app-{identifier}");
        let retained =
            proof.publication_path(&super::protected::app_preview_payload_name(&identifier));
        if retained.try_exists()? {
            proof.link_immutable(OsStr::new(&name), &retained, None)?;
        } else {
            proof
                .store(OsStr::new(&name), &artifact)
                .with_context(|| format!("retain changed application {identifier:?} for its VM"))?;
        }
    }
    proof.store_bytes(
        OsStr::new("seeddesk-app-catalog"),
        &seeddesk_core::canonical_build::repository_catalog_executable_bytes(&catalog)?,
    )?;
    proof.descriptor.sync_all()?;
    validate_protected_artifacts(proof, true)?;
    vm_controller::artifact_names(&proof.pinned_path())?;
    Ok(true)
}

#[cfg(test)]
mod performance_tests {
    use super::*;
    use crate::performance_support as support;
    use std::fs::File;

    /// Compare the former hard-link path with composition that stamps private
    /// copies. Use the checkout filesystem (not tmpfs) and include durable writes
    /// and cleanup. Scale 16 represents forty 16 MiB runtime executables.
    fn measure_baseline_composition(restamp: bool) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.artifacts");
        fs::create_dir_all(&root).unwrap();
        let temporary = tempfile::tempdir_in(root).unwrap();
        let baseline =
            ProtectedArtifactDirectory::create(temporary.path().join("baseline")).unwrap();
        let size = 1024 * 1024 * support::scale();
        let mut image =
            seeddesk_core::build_identity::stamped_executable_image("baseline-revision");
        image.resize(size, 0x5a);
        for index in 0..40 {
            baseline
                .store_bytes(OsStr::new(&format!("executable-{index}")), &image)
                .unwrap();
        }
        let omitted = BTreeSet::new();
        support::measure(
            || {
                let destination =
                    ProtectedArtifactDirectory::create(temporary.path().join("composed")).unwrap();
                copy_protected_executables_with_identity(
                    &baseline,
                    &destination,
                    &omitted,
                    restamp.then_some(("baseline-revision", "app-revision")),
                )
                .unwrap();
                destination.descriptor.sync_all().unwrap();
                let identity = seeddesk_core::build_identity::stamped_build_id_of(
                    &File::open(destination.publication_path("executable-0")).unwrap(),
                )
                .unwrap()
                .unwrap();
                assert_eq!(
                    identity,
                    if restamp {
                        "app-revision"
                    } else {
                        "baseline-revision"
                    }
                );
                (size * 40) as u64
            },
            size * 40,
        );
    }

    #[test]
    #[ignore = "opt-in performance workload"]
    fn benchmark_link_baseline_runtime() {
        measure_baseline_composition(false);
    }

    #[test]
    #[ignore = "opt-in performance workload"]
    fn benchmark_stamp_baseline_runtime() {
        measure_baseline_composition(true);
    }
}

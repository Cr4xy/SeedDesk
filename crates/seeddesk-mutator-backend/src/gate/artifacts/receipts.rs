//! Receipt encoding, persistence, restoration, hashing, and validation.

use crate::gate::artifacts::protected::{
    clear_protected_directory_contents, sync_directory, ProtectedArtifactDirectory,
    BUILD_PROOF_RECEIPT_NAME, VM_LAB_RECEIPT_NAME,
};
use crate::gate::artifacts::types::{AppArtifactSizeAdvisory, BuildReceipt, VmLabReceipt};
use crate::gate::live::build_id_commit;
use crate::gate::scope::{decode_gate_selection, encode_gate_selection};
use crate::is_chat_identity;
use crate::require_owned_real_directory;
use crate::vm_controller;
use crate::ChatWorkspace;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_ARTIFACT;
use seeddesk_core::generation_bundle::{
    generation_bundle_content_id, DESKTOP_BUNDLE_ENTRY, RENDERER_BUNDLE_ENTRY,
};
use seeddesk_core::repository_apps::{GateScope, GateSelection, MAX_GATE_SCOPE_APPLICATIONS};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::Arc,
};

const CONTRACT_BUILD_PROOF_RECEIPT_VERSION: &str = "seeddesk-mutator-build-proof-v10";

pub const VM_LAB_RECEIPT_VERSION: &str = "seeddesk-mutator-vm-lab-v1";
pub const BUILD_PROOF_RECEIPT_VERSION: &str = "seeddesk-mutator-build-proof-v7";
/// Distinct version so older Mutators discard deferred-runtime proofs instead of offering Try.
pub const DEFERRED_RUNTIME_BUILD_PROOF_RECEIPT_VERSION: &str = "seeddesk-mutator-build-proof-v8";
/// Distinct version so older hosts do not restore deferred app-preview proofs as ready to Try.
pub const DEFERRED_APPS_BUILD_PROOF_RECEIPT_VERSION: &str = "seeddesk-mutator-build-proof-v9";
/// The receipt before it named asset repository commits.
pub const APP_SIZE_BUILD_PROOF_RECEIPT_VERSION: &str = "seeddesk-mutator-build-proof-v6";
const MAX_RECEIPT_REPOSITORIES: usize =
    seeddesk_asset_repositories::configuration::MAX_REPOSITORIES;
pub const MAX_BUILD_RECEIPT_BYTES: u64 = 8192;

fn app_size_advisories_match_selection(
    selection: &GateSelection,
    advisories: &[AppArtifactSizeAdvisory],
) -> bool {
    match selection.gate_scope() {
        None => advisories.is_empty(),
        Some(scope) if scope.is_apps() => advisories.iter().all(|advisory| {
            scope
                .application_ids()
                .binary_search(&advisory.application_id)
                .is_ok()
        }),
        Some(_) => true,
    }
}

pub fn validate_protected_artifacts(
    protected: &ProtectedArtifactDirectory,
    require_release_outputs: bool,
) -> Result<()> {
    let metadata = protected
        .descriptor
        .metadata()
        .context("inspect pinned protected artifact directory")?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o777 != 0o700
    {
        bail!("pinned protected artifact directory has unsafe ownership or permissions");
    }
    let mut outputs = 0_usize;
    let mut receipts = 0_usize;
    for entry in fs::read_dir(protected.pinned_path())? {
        let entry = entry?;
        let name = entry.file_name();
        let metadata = fs::symlink_metadata(entry.path())
            .with_context(|| format!("inspect protected build output {name:?}"))?;
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            bail!("protected build output {name:?} has an unsafe type or owner");
        }
        if name == OsStr::new(BUILD_PROOF_RECEIPT_NAME) {
            if metadata.permissions().mode() & 0o777 != 0o400 {
                bail!("durable build proof receipt has unsafe permissions");
            }
            receipts = receipts.saturating_add(1);
        } else if name == OsStr::new(crate::gate::theme_preview::RETAINED) {
            use seeddesk_ui::appearance::theme::repository::{ThemePreview, MAX_CATALOGUE_BYTES};
            ensure!(
                metadata.permissions().mode() & 0o777 == 0o400
                    && metadata.len() <= MAX_CATALOGUE_BYTES as u64,
                "retained theme delta has unsafe permissions or size"
            );
            let mut bytes = Vec::new();
            fs::File::open(entry.path())?
                .take(MAX_CATALOGUE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            ThemePreview::read(&bytes).map_err(anyhow::Error::msg)?;
        } else if super::protected::is_app_preview_document(&name) {
            ensure!(
                metadata.permissions().mode() & 0o777 == 0o400
                    && metadata.len()
                        <= seeddesk_core::desktop_protocol::MAX_PROTOCOL_MESSAGE_BYTES as u64,
                "retained app catalog has unsafe permissions or size"
            );
        } else {
            if metadata.permissions().mode() & 0o777 != 0o500 {
                bail!("protected build output {name:?} is not read-only and executable");
            }
            outputs = outputs.saturating_add(1);
        }
    }
    if require_release_outputs {
        ensure!(outputs > 0, "protected build output is empty");
    }
    ensure!(
        receipts <= 1,
        "durable build proof contains multiple receipts"
    );
    Ok(())
}

pub fn encode_build_receipt(receipt: &BuildReceipt) -> Vec<u8> {
    let version =
        if receipt.runtime_deferred && receipt.gate_scope().is_some_and(GateScope::is_apps) {
            DEFERRED_APPS_BUILD_PROOF_RECEIPT_VERSION
        } else if receipt.runtime_deferred {
            DEFERRED_RUNTIME_BUILD_PROOF_RECEIPT_VERSION
        } else {
            BUILD_PROOF_RECEIPT_VERSION
        };
    let mut encoded = format!(
        "{version}\nhead {}\nruntime-head {}\nselection {}\n",
        receipt.head_oid,
        receipt.runtime_head_oid,
        encode_gate_selection(&receipt.selection)
    );
    if let Some(key) = receipt.contract_key {
        encoded =
            format!("{CONTRACT_BUILD_PROOF_RECEIPT_VERSION}\ncontract {key}\nformat {encoded}");
    }
    for advisory in &receipt.app_size_advisories {
        encoded.push_str(&format!(
            "app-size {} {}\n",
            advisory.application_id, advisory.bytes
        ));
    }
    for (repository, commit) in &receipt.repositories {
        encoded.push_str(&format!("repository {repository} {commit}\n"));
    }
    encoded.into_bytes()
}

/// Completes a durable proof by writing and syncing the receipt last; a crash beforehand leaves an
/// incomplete directory that startup refuses, while the directory already holds any retained
/// runtime output.
pub fn persist_protected_build(
    protected: &ProtectedArtifactDirectory,
    receipt: &BuildReceipt,
) -> Result<()> {
    ensure!(
        receipt.app_size_advisories.len() <= MAX_GATE_SCOPE_APPLICATIONS
            && receipt
                .app_size_advisories
                .windows(2)
                .all(|pair| pair[0].application_id < pair[1].application_id)
            && receipt.app_size_advisories.iter().all(|advisory| {
                AppArtifactSizeAdvisory::new(&advisory.application_id, advisory.bytes).as_ref()
                    == Some(advisory)
            })
            && app_size_advisories_match_selection(
                &receipt.selection,
                &receipt.app_size_advisories,
            ),
        "durable Mutator build receipt has invalid app size advisories"
    );
    ensure!(
        !receipt.runtime_deferred || receipt.awaits_runtime(),
        "only a gated preview can defer its payloads"
    );
    let require_release_outputs =
        receipt.gate_scope().is_some_and(|scope| !scope.is_apps()) && !receipt.runtime_deferred;
    validate_protected_artifacts(protected, require_release_outputs)?;
    let path = protected.pinned_path().join(BUILD_PROOF_RECEIPT_NAME);
    let encoded = encode_build_receipt(receipt);
    if encoded.len() as u64 > MAX_BUILD_RECEIPT_BYTES {
        bail!("durable Mutator build receipt exceeds its size limit");
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("create durable build receipt {}", path.display()))?;
    let written = file
        .write_all(&encoded)
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o400)))
        .and_then(|()| file.sync_all())
        .context("finish durable Mutator build receipt");
    if let Err(error) = written {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    protected
        .descriptor
        .sync_all()
        .context("sync durable Mutator build proof directory")?;
    sync_directory(
        protected
            .path
            .parent()
            .context("durable Mutator build proof has no store directory")?,
        "durable Mutator build-proof store",
    )?;
    protected.keep_across_restarts();
    Ok(())
}

pub fn encode_vm_lab_receipt(receipt: &VmLabReceipt) -> Vec<u8> {
    format!(
        "{VM_LAB_RECEIPT_VERSION}\nhead {}\naccepted false\n",
        receipt.head_oid
    )
    .into_bytes()
}

pub fn persist_vm_lab_bundle(
    protected: &ProtectedArtifactDirectory,
    receipt: &VmLabReceipt,
) -> Result<()> {
    ensure!(
        !receipt.accepted,
        "a VM lab receipt cannot confer acceptance"
    );
    validate_vm_lab_artifacts(protected, false)?;
    let path = protected.pinned_path().join(VM_LAB_RECEIPT_NAME);
    let encoded = encode_vm_lab_receipt(receipt);
    ensure!(
        encoded.len() as u64 <= MAX_BUILD_RECEIPT_BYTES,
        "durable VM lab receipt exceeds its size limit"
    );
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("create durable VM lab receipt {}", path.display()))?;
    file.write_all(&encoded)
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o400)))
        .and_then(|()| file.sync_all())
        .context("finish durable VM lab receipt")?;
    protected
        .descriptor
        .sync_all()
        .context("sync VM lab bundle")?;
    sync_directory(
        protected
            .path
            .parent()
            .context("durable VM lab bundle has no store directory")?,
        "durable Mutator VM-lab store",
    )?;
    protected.keep_across_restarts();
    Ok(())
}

pub fn read_vm_lab_receipt(path: &Path) -> Result<VmLabReceipt> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .context("read durable VM lab receipt")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.permissions().mode() & 0o777 == 0o400
            && metadata.len() <= MAX_BUILD_RECEIPT_BYTES,
        "durable VM lab receipt is unsafe or oversized"
    );
    let mut contents = String::new();
    Read::by_ref(&mut file)
        .take(MAX_BUILD_RECEIPT_BYTES + 1)
        .read_to_string(&mut contents)?;
    let mut lines = contents.lines();
    ensure!(
        lines.next() == Some(VM_LAB_RECEIPT_VERSION),
        "durable VM lab receipt has an unsupported version"
    );
    let head_oid = lines
        .next()
        .and_then(|line| line.strip_prefix("head "))
        .context("durable VM lab receipt omitted its exact HEAD")?
        .to_owned();
    ensure!(
        lines.next() == Some("accepted false") && lines.next().is_none(),
        "durable VM lab receipt tried to claim acceptance or contains trailing data"
    );
    Ok(VmLabReceipt {
        head_oid,
        accepted: false,
    })
}

pub fn validate_vm_lab_artifacts(
    protected: &ProtectedArtifactDirectory,
    require_receipt: bool,
) -> Result<()> {
    let metadata = protected.descriptor.metadata()?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.permissions().mode() & 0o777 == 0o700,
        "pinned VM lab directory has unsafe ownership or permissions"
    );
    let mut outputs = 0_usize;
    let mut receipts = 0_usize;
    for entry in fs::read_dir(protected.pinned_path())? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == unsafe { libc::geteuid() },
            "VM lab bundle contains an unsafe entry"
        );
        if entry.file_name() == OsStr::new(VM_LAB_RECEIPT_NAME) {
            ensure!(
                metadata.permissions().mode() & 0o777 == 0o400,
                "VM lab receipt has unsafe permissions"
            );
            receipts += 1;
        } else {
            ensure!(
                metadata.permissions().mode() & 0o777 == 0o500,
                "VM lab artifact is not read-only and executable"
            );
            outputs += 1;
        }
    }
    ensure!(
        outputs > 0,
        "VM lab bundle contains no executable artifacts"
    );
    ensure!(
        receipts == usize::from(require_receipt),
        "VM lab bundle completion receipt count is invalid"
    );
    for required in vm_controller::REQUIRED_BASE_ARTIFACTS {
        ensure!(
            protected.pinned_path().join(required).is_file(),
            "VM lab bundle omitted {required}"
        );
    }
    // The fault-instrumented twins are optional: a bundle composed over the
    // chat's copied canonical runtime has none, and the fault profile refuses
    // such a bundle when it boots, saying how to build one that has them.
    Ok(())
}

pub fn restore_vm_lab_bundle(
    workspace: &ChatWorkspace,
) -> Result<Option<(VmLabReceipt, Arc<ProtectedArtifactDirectory>)>> {
    restore_vm_lab_bundle_at(&workspace.vm_lab_path)
}

/// Restore a diagnostic-only bundle at a trusted host-selected path.
pub fn restore_vm_lab_bundle_at(
    path: &Path,
) -> Result<Option<(VmLabReceipt, Arc<ProtectedArtifactDirectory>)>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            bail!("durable VM lab bundle is not a real directory")
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect durable VM lab bundle"),
    }
    let protected = Arc::new(ProtectedArtifactDirectory::open(path)?);
    validate_vm_lab_artifacts(&protected, true)?;
    let receipt = read_vm_lab_receipt(&protected.pinned_path().join(VM_LAB_RECEIPT_NAME))?;
    protected.keep_across_restarts();
    Ok(Some((receipt, protected)))
}

pub fn clear_vm_lab_bundle(workspace: &ChatWorkspace) -> Result<()> {
    let store = workspace
        .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Lab)?;
    if workspace.vm_lab_path.parent() != Some(store.as_path())
        || workspace.vm_lab_path.file_name() != Some(OsStr::new(&workspace.identity))
    {
        bail!("durable VM lab path is outside its trusted store");
    }
    clear_protected_build_path(&store, &workspace.identity)
}

pub fn restore_protected_build(
    workspace: &ChatWorkspace,
) -> Result<Option<(BuildReceipt, Arc<ProtectedArtifactDirectory>)>> {
    match fs::symlink_metadata(&workspace.build_proof_path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            bail!("durable Mutator build proof is not a real directory")
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect durable Mutator build proof"),
    }
    let protected = Arc::new(ProtectedArtifactDirectory::open(
        &workspace.build_proof_path,
    )?);
    let receipt_path = protected.pinned_path().join(BUILD_PROOF_RECEIPT_NAME);
    if !receipt_path.exists() {
        bail!("durable Mutator build proof has no completion receipt");
    }
    let receipt = read_build_receipt_file(&receipt_path, "durable Mutator build receipt")?;
    let receipt_metadata = fs::symlink_metadata(&receipt_path)?;
    if receipt_metadata.file_type().is_symlink()
        || receipt_metadata.permissions().mode() & 0o777 != 0o400
    {
        bail!("durable Mutator build receipt has unsafe permissions");
    }
    validate_protected_artifacts(
        &protected,
        receipt.gate_scope().is_some_and(|scope| !scope.is_apps()) && !receipt.runtime_deferred,
    )?;
    protected.keep_across_restarts();
    Ok(Some((receipt, protected)))
}

pub fn clear_protected_build(workspace: &ChatWorkspace) -> Result<()> {
    let store = workspace
        .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Proof)?;
    if workspace.build_proof_path.parent() != Some(store.as_path())
        || workspace.build_proof_path.file_name() != Some(OsStr::new(&workspace.identity))
    {
        bail!("durable Mutator build proof path is outside its trusted store");
    }
    clear_protected_build_path(&store, &workspace.identity)
}

const PREVIEW_BUILD_STAGING_SUFFIX: &str = ".preview-build";

/// Where a preview build freezes the runtime it builds: a sibling of the
/// chat's durable proof in the same trusted store, so the completed proof
/// can take the deferred one's place in one exchange of the two names.
pub fn preview_build_staging_path(workspace: &ChatWorkspace) -> Result<std::path::PathBuf> {
    let store = workspace
        .private_store(seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Proof)?;
    ensure!(
        workspace.build_proof_path.parent() == Some(store.as_path())
            && workspace.build_proof_path.file_name() == Some(OsStr::new(&workspace.identity)),
        "durable Mutator build proof path is outside its trusted store"
    );
    Ok(store.join(format!(
        "{}{PREVIEW_BUILD_STAGING_SUFFIX}",
        workspace.identity
    )))
}

pub fn clear_preview_build_staging(workspace: &ChatWorkspace) -> Result<()> {
    let staging = preview_build_staging_path(workspace)?;
    let metadata = match fs::symlink_metadata(&staging) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect a preview build's staging directory"),
    };
    ensure!(
        !metadata.file_type().is_symlink()
            && metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() },
        "refusing to clear an unsafe preview build staging path"
    );
    clear_protected_directory_contents(&staging)?;
    fs::remove_dir(&staging)
        .with_context(|| format!("clear preview build staging {}", staging.display()))
}

/// Atomically exchanges the staged completed preview proof into the durable proof's place so the
/// chat holds an acceptance at every moment, removes the displaced deferred proof, and opens the
/// installed directory.
pub fn install_preview_build(
    workspace: &ChatWorkspace,
    staged: &ProtectedArtifactDirectory,
) -> Result<Arc<ProtectedArtifactDirectory>> {
    let staging = preview_build_staging_path(workspace)?;
    ensure!(
        staged.path == staging,
        "a preview build froze its runtime outside its staging path"
    );
    let staging_name = std::ffi::CString::new(staging.as_os_str().as_encoded_bytes())
        .context("name a preview build's staging directory")?;
    let proof_name =
        std::ffi::CString::new(workspace.build_proof_path.as_os_str().as_encoded_bytes())
            .context("name the durable Mutator build proof")?;
    let exchanged = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            staging_name.as_ptr(),
            libc::AT_FDCWD,
            proof_name.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if exchanged != 0 {
        return Err(io::Error::last_os_error())
            .context("put the completed preview proof in the deferred proof's place");
    }
    let store = staging
        .parent()
        .context("a preview build's staging directory has no store")?;
    sync_directory(store, "durable Mutator build-proof store")?;
    clear_preview_build_staging(workspace)?;
    let installed = Arc::new(ProtectedArtifactDirectory::open(
        &workspace.build_proof_path,
    )?);
    installed.keep_across_restarts();
    Ok(installed)
}

/// Clears a chat's broker-owned build evidence without requiring its checkout to exist, because an
/// archived checkout may be reclaimed before its empty conversation is deleted while the proof
/// remains in the shared store.
pub fn clear_protected_build_path(store: &Path, identity: &str) -> Result<()> {
    ensure!(
        is_chat_identity(identity),
        "durable Mutator build proof names an invalid chat identity"
    );
    require_owned_real_directory(store, "durable Mutator build-proof store")?;
    let build_proof_path = store.join(identity);
    let metadata = match fs::symlink_metadata(&build_proof_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect durable Mutator build proof"),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        bail!("refusing to clear an unsafe durable Mutator build proof path");
    }
    clear_protected_directory_contents(&build_proof_path)?;
    fs::remove_dir(&build_proof_path).with_context(|| {
        format!(
            "clear durable Mutator build proof {}",
            build_proof_path.display()
        )
    })?;
    sync_directory(store, "durable Mutator build-proof store")
}

pub fn read_build_receipt_file(path: &Path, label: &str) -> Result<BuildReceipt> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("read {label} {}", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.len() > MAX_BUILD_RECEIPT_BYTES
    {
        bail!("{label} is not a bounded regular file owned by this user");
    }
    let mut contents = String::new();
    Read::by_ref(&mut file)
        .take(MAX_BUILD_RECEIPT_BYTES + 1)
        .read_to_string(&mut contents)
        .context("read bounded Mutator build receipt")?;
    if !contents.ends_with('\n') || contents.len() as u64 > MAX_BUILD_RECEIPT_BYTES {
        bail!("Mutator build receipt is oversized or not newline-terminated");
    }
    let mut lines = contents.lines();
    let mut version = lines
        .next()
        .context("Mutator build receipt omitted its version")?;
    let contract_key = if version == CONTRACT_BUILD_PROOF_RECEIPT_VERSION {
        let key = lines
            .next()
            .and_then(|line| line.strip_prefix("contract "))
            .context("Mutator build receipt omitted its desktop contract key")?;
        let key =
            seeddesk_core::desktop_contract::ContractKey::parse(key).map_err(anyhow::Error::msg)?;
        version = lines
            .next()
            .and_then(|line| line.strip_prefix("format "))
            .context("Mutator build receipt omitted its nested format")?;
        Some(key)
    } else {
        None
    };
    ensure!(
        matches!(
            version,
            DEFERRED_APPS_BUILD_PROOF_RECEIPT_VERSION
                | DEFERRED_RUNTIME_BUILD_PROOF_RECEIPT_VERSION
                | BUILD_PROOF_RECEIPT_VERSION
                | APP_SIZE_BUILD_PROOF_RECEIPT_VERSION
        ),
        "Mutator build receipt has an unsupported version"
    );
    let head = lines
        .next()
        .and_then(|line| line.strip_prefix("head "))
        .context("Mutator build receipt omitted its exact HEAD")?
        .to_owned();
    ensure!(
        build_id_commit(&head) == Some(head.as_str()),
        "Mutator build receipt has an invalid source revision"
    );
    let runtime_head_oid = lines
        .next()
        .and_then(|line| line.strip_prefix("runtime-head "))
        .context("Mutator build receipt omitted its runtime revision")?
        .to_owned();
    let selection = decode_gate_selection(
        lines
            .next()
            .and_then(|line| line.strip_prefix("selection "))
            .context("Mutator build receipt omitted its gate selection")?,
    )?;
    ensure!(
        build_id_commit(&runtime_head_oid) == Some(runtime_head_oid.as_str()),
        "Mutator build receipt has an invalid runtime revision"
    );
    ensure!(
        selection.is_no_gate() || runtime_head_oid == head,
        "a gated Mutator build receipt cannot name a different runtime revision"
    );
    let mut app_size_advisories = Vec::new();
    let mut repositories: Vec<(String, String)> = Vec::new();
    let runtime_deferred = matches!(
        version,
        DEFERRED_RUNTIME_BUILD_PROOF_RECEIPT_VERSION | DEFERRED_APPS_BUILD_PROOF_RECEIPT_VERSION
    );
    if matches!(
        version,
        DEFERRED_APPS_BUILD_PROOF_RECEIPT_VERSION
            | DEFERRED_RUNTIME_BUILD_PROOF_RECEIPT_VERSION
            | BUILD_PROOF_RECEIPT_VERSION
            | APP_SIZE_BUILD_PROOF_RECEIPT_VERSION
    ) {
        for line in lines {
            if let Some(fields) = line.strip_prefix("repository ").filter(|_| {
                matches!(
                    version,
                    DEFERRED_APPS_BUILD_PROOF_RECEIPT_VERSION
                        | DEFERRED_RUNTIME_BUILD_PROOF_RECEIPT_VERSION
                        | BUILD_PROOF_RECEIPT_VERSION
                )
            }) {
                let (repository, commit) = fields
                    .split_once(' ')
                    .context("Mutator build proof receipt has an invalid repository line")?;
                ensure!(
                    seeddesk_asset_repositories::RepositoryName::parse(repository).is_ok()
                        && build_id_commit(commit) == Some(commit),
                    "Mutator build proof receipt names an invalid repository commit"
                );
                ensure!(
                    repositories
                        .last()
                        .is_none_or(|(previous, _)| previous.as_str() < repository),
                    "Mutator build proof repositories are not sorted without repetition"
                );
                repositories.push((repository.to_owned(), commit.to_owned()));
                ensure!(
                    repositories.len() <= MAX_RECEIPT_REPOSITORIES,
                    "Mutator build proof names too many repositories"
                );
                continue;
            }
            ensure!(
                repositories.is_empty(),
                "Mutator build proof receipt names an app size after its repositories"
            );
            let fields = line
                .strip_prefix("app-size ")
                .and_then(|fields| fields.split_once(' '))
                .context("Mutator build proof receipt contains unexpected trailing data")?;
            let bytes = fields
                .1
                .parse::<u64>()
                .context("Mutator build proof receipt has an invalid app size")?;
            let advisory = AppArtifactSizeAdvisory::new(fields.0, bytes)
                .context("Mutator build proof receipt has an invalid app size advisory")?;
            ensure!(
                app_size_advisories
                    .last()
                    .is_none_or(|previous: &AppArtifactSizeAdvisory| {
                        previous.application_id < advisory.application_id
                    }),
                "Mutator build proof app size advisories are not sorted without repetition"
            );
            app_size_advisories.push(advisory);
            ensure!(
                app_size_advisories.len() <= MAX_GATE_SCOPE_APPLICATIONS,
                "Mutator build proof contains too many app size advisories"
            );
        }
        ensure!(
            app_size_advisories_match_selection(&selection, &app_size_advisories),
            "Mutator build proof app size advisories do not match its gate selection"
        );
    } else if lines.next().is_some() {
        bail!("Mutator build proof receipt contains unexpected trailing data");
    }
    ensure!(
        version != DEFERRED_APPS_BUILD_PROOF_RECEIPT_VERSION
            || selection.gate_scope().is_some_and(GateScope::is_apps),
        "a deferred app proof must name a registry preview"
    );
    ensure!(
        version != DEFERRED_RUNTIME_BUILD_PROOF_RECEIPT_VERSION
            || selection.gate_scope().is_some_and(|scope| !scope.is_apps()),
        "a deferred runtime proof must name a complete generation"
    );
    let receipt = BuildReceipt {
        head_oid: head,
        contract_key,
        runtime_head_oid,
        selection,
        app_size_advisories,
        repositories,
        runtime_deferred,
    };
    ensure!(
        !receipt.runtime_deferred || receipt.awaits_runtime(),
        "a Mutator build receipt deferred the runtime of an acceptance that leaves none"
    );
    Ok(receipt)
}

/// Maps release-build binary names to the components of a generation; only that mapping belongs
/// here.
pub struct GenerationReleaseOutputs {
    /// Protected output name of the hot-reloadable desktop worker.
    pub desktop: String,
    /// Protected output name of the hot-reloadable render daemon.
    pub renderer: String,
    /// Each application artifact identity and its protected output name.
    pub applications: BTreeMap<String, String>,
}

/// Predicts the generation ID the trusted controller assigns; delegates bundle layout and hashing
/// to `seeddesk_core::generation_bundle` because an earlier publisher-only entry caused ID
/// mismatches that broke every session preview.
pub fn expected_candidate_id(protected: &ProtectedArtifactDirectory) -> Result<String> {
    let outputs = generation_release_outputs(protected)?;
    let applications = outputs
        .applications
        .iter()
        .map(|(artifact, output)| (artifact.clone(), protected.publication_path(output)))
        .collect();
    generation_bundle_content_id(
        &protected.publication_path(&outputs.desktop),
        &protected.publication_path(&outputs.renderer),
        &applications,
    )
}

pub fn generation_release_outputs(
    protected: &ProtectedArtifactDirectory,
) -> Result<GenerationReleaseOutputs> {
    let mut desktop = None;
    let mut renderer = None;
    let mut applications = BTreeMap::new();
    for entry in fs::read_dir(protected.pinned_path())? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("protected release output name is not UTF-8"))?;
        if name == DESKTOP_BUNDLE_ENTRY {
            desktop = Some(name);
            continue;
        }
        if name == RENDERER_BUNDLE_ENTRY {
            renderer = Some(name);
            continue;
        }
        if matches!(name.as_str(), "seeddesk" | "seeddeskctl") || name == BUILD_PROOF_RECEIPT_NAME {
            continue;
        }
        if let Some(artifact) = seeddesk_core::canonical_build::generation_application_name(&name) {
            applications.insert(artifact.to_owned(), name.clone());
        }
    }
    let desktop = desktop.context("protected build omitted seeddesk-desktop")?;
    let renderer = renderer.context("protected build omitted seeddesk-renderer")?;
    ensure!(
        applications.contains_key(REPOSITORY_CATALOG_ARTIFACT),
        "protected build omitted seeddesk-app-catalog"
    );
    Ok(GenerationReleaseOutputs {
        desktop,
        renderer,
        applications,
    })
}

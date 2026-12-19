//! Host-side External Asset Repository ingestion and dual-lens Quarantine
//! review orchestration.
//!
//! Operates strictly on the host against an already-cloned local External asset
//! repository (`locations.clone_directory(name)`): zero network access, zero
//! Git hooks, zero `.gitattributes`, and zero foreign code execution. Published
//! immutable bundles reuse the exact same `.quarantine-v1` taint ordering,
//! isolated cell sandboxes (`--unshare-net` + `HostEgressProxy`), and dual-lens
//! review chats as GitHub pull request reviews.

use std::{
    fs::{self, DirBuilder},
    os::unix::fs::DirBuilderExt,
    path::Path,
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_asset_repositories::{
    approvals::ApprovedRepository, configuration, credentials, snapshot, status, Locations,
    RepositoryName,
};

use crate::{
    quarantine::{
        fact_sheet::{analyze_asset_repository_fact_sheet, analyze_pr_bundle, PrFactSheet},
        ingest::{
            commit_exists_in_repo, ensure_private_subdirectory, extract_commit_tree,
            generate_unified_diff, load_pr_bundle, require_quarantine_storage_root,
            run_bounded_host_command, safe_git_command, write_private_bytes_atomic,
            write_private_json_atomic, BundleManifest, IngestedPrBundle, PrBundleComment,
            PrBundleMetadata, PrCommentKind, StagingDirCleanup, BUNDLE_BASE_TREE_DIR,
            BUNDLE_DIFF_FILE, BUNDLE_FACT_SHEET_FILE, BUNDLE_MANIFEST_FILE, BUNDLE_METADATA_FILE,
            BUNDLE_PR_TREE_DIR, GIT_INGEST_WATCHDOG, GIT_LOCAL_TIMEOUT, MAX_GIT_STDERR_BYTES,
        },
        review::{
            create_quarantine_review_chats_for_bundle, validate_quarantine_model,
            StartedQuarantineChat,
        },
    },
    store::{quarantine_bundle_directory, quarantine_storage_directory, QuarantineSource},
    AgentModel,
};

const MAX_COMMIT_METADATA_BYTES: usize = 256 * 1024;
const MAX_RANGE_COMMIT_COMMENTS: usize = 32;

pub fn external_asset_repo_bundle_label(name: &RepositoryName, candidate_commit: &str) -> String {
    let short = &candidate_commit[..10.min(candidate_commit.len())];
    format!("External repository {name} @ {short}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartExternalAssetRepoReviewRequest {
    pub repository: RepositoryName,
    /// Explicit candidate commit to review; defaults to `status.upstream` or `status.head`.
    pub candidate_commit: Option<String>,
    pub code_review_model: AgentModel,
    pub security_lens_model: Option<AgentModel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartedExternalAssetRepoReview {
    pub bundle_id: String,
    pub review_group_id: Option<String>,
    pub repository: RepositoryName,
    pub base_commit: Option<String>,
    pub candidate_commit: String,
    pub fact_sheet: PrFactSheet,
    pub chats: Vec<StartedQuarantineChat>,
}

/// Ingests a local clone commit into an immutable host bundle without network, hooks,
/// .gitattributes, or executing foreign code.
/// Extracts both base_tree/ and pr_tree/ for a bounded diff.patch, or uses an empty base_tree/
/// against Git's empty tree when base_commit is None.
pub fn ingest_external_asset_repository_bundle(
    locations: &Locations,
    name: &RepositoryName,
    base_commit: Option<&str>,
    candidate_commit: &str,
    approved: Option<&ApprovedRepository>,
    storage_root: &Path,
    programs_readable: bool,
) -> Result<IngestedPrBundle> {
    require_quarantine_storage_root(storage_root)?;
    ensure!(
        configuration::is_valid_commit(candidate_commit),
        "Candidate commit must be a 40- or 64-character lowercase hexadecimal Git revision."
    );
    if let Some(base) = base_commit {
        ensure!(
            configuration::is_valid_commit(base),
            "Base commit must be a 40- or 64-character lowercase hexadecimal Git revision."
        );
    }

    let clone_git_dir = verified_clone_git_directory(locations, name)?;

    ensure!(
        commit_exists_in_repo(&clone_git_dir, None, candidate_commit, false)?,
        "Candidate commit {candidate_commit} is not present in the local clone of {name}."
    );
    if let Some(base) = base_commit {
        ensure!(
            commit_exists_in_repo(&clone_git_dir, None, base, false)?,
            "Approved base commit {base} is not present in the local clone of {name}."
        );
    }

    let bundle_id = uuid::Uuid::new_v4().simple().to_string();
    crate::validate_chat_identity(&bundle_id).context("Generated invalid bundle identity")?;

    let staging_root = ensure_private_subdirectory(storage_root, "staging")?;
    let staging_dir = staging_root.join(&bundle_id);
    DirBuilder::new()
        .mode(0o700)
        .create(&staging_dir)
        .with_context(|| format!("Create bundle staging directory {}", staging_dir.display()))?;
    let _staging_cleanup = StagingDirCleanup(staging_dir.clone());

    let staged_bundle_dir = staging_dir.join("bundle");
    DirBuilder::new()
        .mode(0o700)
        .create(&staged_bundle_dir)
        .context("Create staged quarantine bundle directory")?;

    let base_tree_dir = staged_bundle_dir.join(BUNDLE_BASE_TREE_DIR);
    let pr_tree_dir = staged_bundle_dir.join(BUNDLE_PR_TREE_DIR);

    let diff_base_oid = match base_commit {
        Some(base) => {
            extract_commit_tree(&clone_git_dir, None, base, &base_tree_dir, false)
                .context("Extract approved base commit tree")?;
            base.to_owned()
        }
        None => {
            DirBuilder::new()
                .mode(0o700)
                .create(&base_tree_dir)
                .context("Create empty base_tree directory for initial external review")?;
            compute_empty_tree_oid(&clone_git_dir)?
        }
    };
    extract_commit_tree(&clone_git_dir, None, candidate_commit, &pr_tree_dir, false)
        .context("Extract external repository candidate commit tree")?;

    let diff_bytes = generate_unified_diff(
        &clone_git_dir,
        None,
        &diff_base_oid,
        candidate_commit,
        false,
    )
    .context("Generate bounded unified diff for external repository")?;

    let (title, description, author) = read_commit_summary(&clone_git_dir, candidate_commit, name)?;
    let comments = read_range_commit_comments(&clone_git_dir, base_commit, candidate_commit)?;
    let (repo_url, base_ref) = resolve_safe_repo_metadata(locations, name);

    let metadata = PrBundleMetadata {
        schema: 1,
        repository: name.as_str().to_owned(),
        number: 1,
        url: repo_url,
        title,
        description,
        author,
        base_ref,
        base_sha: diff_base_oid,
        head_sha: candidate_commit.to_owned(),
        fetched_unix_ms: seeddesk_core::clock::wall_unix_millis(),
        comments,
    };
    metadata.validate()?;

    let diff_text = String::from_utf8_lossy(&diff_bytes);
    let scan_metadata = metadata.to_scan_metadata();
    let mut fact_sheet =
        analyze_pr_bundle(&base_tree_dir, &pr_tree_dir, &diff_text, &scan_metadata)
            .context("Analyze ingested external asset repository bundle")?;
    let mut asset_fact_sheet = analyze_asset_repository_fact_sheet(
        name.as_str(),
        base_commit.map(|_| base_tree_dir.as_path()),
        &pr_tree_dir,
        base_commit,
        candidate_commit,
        approved,
        programs_readable,
    )
    .context("Analyze external asset repository capabilities, traps, and dependencies")?;
    asset_fact_sheet.channel_peers = super::fact_sheet::asset_channel_peers(
        name.as_str(),
        &asset_fact_sheet.risk_profile,
        &seeddesk_asset_repositories::channel_peers::installed(locations, Some(name)),
    );
    fact_sheet.asset_repository = Some(asset_fact_sheet);

    let label = external_asset_repo_bundle_label(name, candidate_commit);
    let manifest = BundleManifest {
        schema: 1,
        bundle_id: bundle_id.clone(),
        source: QuarantineSource::ExternalBundle { label },
        created_unix_ms: seeddesk_core::clock::wall_unix_millis(),
        has_precheck: false,
    };
    manifest.validate()?;

    write_private_json_atomic(
        &staged_bundle_dir.join(BUNDLE_MANIFEST_FILE),
        &manifest,
        "bundle manifest",
    )?;
    write_private_json_atomic(
        &staged_bundle_dir.join(BUNDLE_METADATA_FILE),
        &metadata,
        "external repository metadata",
    )?;
    write_private_bytes_atomic(
        &staged_bundle_dir.join(BUNDLE_DIFF_FILE),
        &diff_bytes,
        "external repository diff",
    )?;
    write_private_json_atomic(
        &staged_bundle_dir.join(BUNDLE_FACT_SHEET_FILE),
        &fact_sheet,
        "external repository fact sheet",
    )?;

    let bundles_root = ensure_private_subdirectory(storage_root, "bundles")?;
    let final_bundle_dir = bundles_root.join(&bundle_id);
    ensure!(
        fs::symlink_metadata(&final_bundle_dir).is_err(),
        "Quarantine bundle directory already exists for {bundle_id}."
    );
    fs::rename(&staged_bundle_dir, &final_bundle_dir).with_context(|| {
        format!(
            "Publish quarantine bundle atomically to {}",
            final_bundle_dir.display()
        )
    })?;
    crate::restrict_directory_durably(&final_bundle_dir, 0o700, "published quarantine bundle")?;
    crate::sync_directory(&bundles_root, "quarantine bundles directory")?;

    let verified_dir = quarantine_bundle_directory(storage_root, &bundle_id)?;
    ensure!(
        verified_dir == final_bundle_dir,
        "Published bundle directory did not match quarantine bundle location."
    );

    Ok(IngestedPrBundle {
        bundle_id,
        bundle_dir: verified_dir,
        manifest,
        metadata,
        fact_sheet,
    })
}

pub fn start_external_asset_repo_review(
    canonical_root: &Path,
    locations: &Locations,
    request: &StartExternalAssetRepoReviewRequest,
) -> Result<StartedExternalAssetRepoReview> {
    validate_quarantine_model(request.code_review_model)?;
    if let Some(security_model) = request.security_lens_model {
        validate_quarantine_model(security_model)?;
    }

    let snapshot = snapshot::read_whole(locations)
        .context("Read Asset Repositories configuration and approvals")?;
    let config = snapshot
        .configuration
        .map_err(|error| anyhow::anyhow!("Read Asset Repositories configuration: {error}"))?;
    let Some(entry) = config.repository(&request.repository) else {
        bail!(
            "External repository {} is not listed in Asset Repositories configuration.",
            request.repository
        );
    };
    ensure!(
        entry.trust.is_external(),
        "Repository {} is co-developed; Quarantine external repository reviews apply only to External asset repositories.",
        request.repository
    );

    let repo_statuses = status::read(locations)
        .map_err(|error| anyhow::anyhow!("Read Asset Repositories status: {error}"))?;
    let repo_status = repo_statuses.repositories.get(&request.repository);
    if let Some(rewritten) = repo_status.and_then(|s| s.history_rewritten.as_ref()) {
        bail!(
            "History was rewritten on external repository {} (expected {}, found {}). Resolve the history-rewrite warning before starting a Quarantine review.",
            request.repository,
            rewritten.expected,
            rewritten.found
        );
    }

    let candidate_commit = match &request.candidate_commit {
        Some(explicit) => {
            let trimmed = explicit.trim().to_ascii_lowercase();
            ensure!(
                configuration::is_valid_commit(&trimmed),
                "Candidate commit must be a 40- or 64-character hexadecimal Git revision."
            );
            trimmed
        }
        None => {
            let resolved = repo_status
                .and_then(|s| s.upstream.as_deref().or(s.head.as_deref()))
                .with_context(|| {
                    format!(
                        "No fetched candidate commit is available yet for external repository {}. Wait for its clone or fetch to finish first.",
                        request.repository
                    )
                })?
                .trim()
                .to_ascii_lowercase();
            ensure!(
                configuration::is_valid_commit(&resolved),
                "Recorded candidate commit for external repository {} is not a valid Git revision.",
                request.repository
            );
            resolved
        }
    };

    let base_commit = entry.approved_commit.clone();
    let approvals_doc = snapshot.approvals.map_err(|error| {
        anyhow::anyhow!("Read Asset Repositories capability approvals: {error}")
    })?;
    let approved = base_commit
        .as_deref()
        .and_then(|_| approvals_doc.repository(&request.repository));

    let storage_root = quarantine_storage_directory(canonical_root)?;
    let ingested = ingest_external_asset_repository_bundle(
        locations,
        &request.repository,
        base_commit.as_deref(),
        &candidate_commit,
        approved,
        &storage_root,
        snapshot.theme_modules.is_ok(),
    )?;

    let loaded = load_pr_bundle(&ingested.bundle_dir)
        .context("Load published external asset repository bundle after ingestion")?;
    let created = create_quarantine_review_chats_for_bundle(
        canonical_root,
        &storage_root,
        &loaded,
        &loaded.manifest.source,
        request.code_review_model,
        request.security_lens_model,
    )?;

    Ok(StartedExternalAssetRepoReview {
        bundle_id: loaded.manifest.bundle_id,
        review_group_id: created.review_group_id,
        repository: request.repository.clone(),
        base_commit,
        candidate_commit,
        fact_sheet: loaded.fact_sheet,
        chats: created.chats,
    })
}

/// The person's press of Approve on an External repository review card: the
/// review's bundle and the exact commits the card showed, as the host
/// recorded them in that bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApproveExternalAssetRepoCommitRequest {
    pub bundle_id: String,
    pub repository: RepositoryName,
    /// The approved commit the review compared with; `None` for a first
    /// approval.
    pub base_commit: Option<String>,
    pub candidate_commit: String,
}

/// Why an approval press approved nothing. Each is something that changed or
/// does not hold at press time; nothing was written for any of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalAssetRepoApprovalRefusal {
    /// The review's bundle could not be read, or does not name exactly this
    /// repository and these commits.
    ReviewUnreadable,
    /// The repository list or the repository status could not be read.
    StateUnreadable,
    /// The repository is no longer listed, or no longer external.
    NotExternal,
    /// Its history was found rewritten; a commit of it is approved only after
    /// it is removed and added again.
    HistoryRewritten,
    /// The capability approvals file could not be read, so nothing may be
    /// recorded in it.
    ApprovalsUnreadable,
    /// The reviewed commit brings theme programs, and the list of those
    /// approved could not be read, so none may be recorded in it.
    ProgramsUnreadable,
    AlreadyApproved,
    /// The approved commit is no longer the one the review compared with.
    ApprovedCommitMoved,
    /// SeedDesk could not read every package of the reviewed commit.
    ProfileProblems,
    /// The reviewed commit is not the commit the clone has checked out or a
    /// later commit on its history.
    NotDescendant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalAssetRepoApproval {
    /// `commit` is now the repository's approved commit, recorded with what
    /// its apps and themes ask for.
    Approved {
        repository: RepositoryName,
        commit: String,
    },
    Refused(ExternalAssetRepoApprovalRefusal),
}

/// Re-reads repository list, status, and approvals at press time, refusing with no writes if any
/// precondition or profile check fails.
/// App capabilities and theme programs come strictly from the review's own bundle, never from the
/// caller.
pub fn approve_external_asset_repo_commit(
    canonical_root: &Path,
    locations: &Locations,
    request: &ApproveExternalAssetRepoCommitRequest,
    now_unix_ms: u64,
) -> Result<ExternalAssetRepoApproval> {
    use ExternalAssetRepoApprovalRefusal as Refusal;
    let refused = |refusal| Ok(ExternalAssetRepoApproval::Refused(refusal));
    let Some(asset) = reviewed_asset_fact_sheet(canonical_root, &request.bundle_id) else {
        return refused(Refusal::ReviewUnreadable);
    };
    if asset.repository != request.repository.as_str()
        || asset.candidate_commit != request.candidate_commit
        || asset.base_commit != request.base_commit
        || !configuration::is_valid_commit(&asset.candidate_commit)
    {
        return refused(Refusal::ReviewUnreadable);
    }
    approve_reviewed_commit(locations, &request.repository, &asset, now_unix_ms)
}

fn reviewed_asset_fact_sheet(
    canonical_root: &Path,
    bundle_id: &str,
) -> Option<crate::quarantine::fact_sheet::AssetRepositoryFactSheet> {
    let storage_root = crate::store::existing_quarantine_storage_directory(canonical_root)
        .ok()
        .flatten()?;
    let bundle_dir = crate::store::existing_quarantine_bundle_directory(&storage_root, bundle_id)
        .ok()
        .flatten()?;
    load_pr_bundle(&bundle_dir)
        .ok()?
        .fact_sheet
        .asset_repository
}

fn approve_reviewed_commit(
    locations: &Locations,
    name: &RepositoryName,
    asset: &crate::quarantine::fact_sheet::AssetRepositoryFactSheet,
    now_unix_ms: u64,
) -> Result<ExternalAssetRepoApproval> {
    use ExternalAssetRepoApprovalRefusal as Refusal;
    let refused = |refusal| Ok(ExternalAssetRepoApproval::Refused(refusal));
    let Ok(snapshot) = snapshot::read_whole(locations) else {
        return refused(Refusal::StateUnreadable);
    };
    let Ok(listed) = snapshot.configuration else {
        return refused(Refusal::StateUnreadable);
    };
    let Some(entry) = listed
        .repository(name)
        .filter(|entry| entry.trust.is_external())
    else {
        return refused(Refusal::NotExternal);
    };
    let Ok(statuses) = status::read(locations) else {
        return refused(Refusal::StateUnreadable);
    };
    if statuses
        .repositories
        .get(name)
        .is_some_and(|recorded| recorded.history_rewritten.is_some())
    {
        return refused(Refusal::HistoryRewritten);
    }
    if snapshot.approvals.is_err() {
        return refused(Refusal::ApprovalsUnreadable);
    }
    if snapshot.theme_modules.is_err() && !asset.risk_profile.theme_modules.is_empty() {
        return refused(Refusal::ProgramsUnreadable);
    }
    if entry.approved_commit.as_deref() == Some(asset.candidate_commit.as_str()) {
        return refused(Refusal::AlreadyApproved);
    }
    if entry.approved_commit != asset.base_commit {
        return refused(Refusal::ApprovedCommitMoved);
    }
    if !asset.risk_profile.problems.is_empty() {
        return refused(Refusal::ProfileProblems);
    }
    let Ok(clone_git_dir) = verified_clone_git_directory(locations, name) else {
        return refused(Refusal::NotDescendant);
    };
    if !candidate_descends_from_head(&clone_git_dir, &asset.candidate_commit)? {
        return refused(Refusal::NotDescendant);
    }
    let recorded = configuration::approve_commit_with_profile(
        locations,
        name,
        &asset.candidate_commit,
        &asset.risk_profile,
        &Default::default(),
        now_unix_ms,
    )
    .map_err(|error| anyhow::anyhow!("Record the approval of {name}: {error}"))?;
    if !recorded {
        // Settings changed the repository between the reads and the write.
        return refused(Refusal::NotExternal);
    }
    Ok(ExternalAssetRepoApproval::Approved {
        repository: name.clone(),
        commit: asset.candidate_commit.clone(),
    })
}

fn candidate_descends_from_head(clone_git_dir: &Path, candidate: &str) -> Result<bool> {
    let mut command = safe_git_command(clone_git_dir, None, false);
    command.args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        256,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Read the commit the external repository's clone has checked out")?;
    if !outcome.status.success() {
        return Ok(false);
    }
    let head = String::from_utf8_lossy(&outcome.stdout)
        .trim()
        .to_ascii_lowercase();
    if !configuration::is_valid_commit(&head) {
        return Ok(false);
    }
    if head == candidate {
        return Ok(true);
    }
    if !commit_exists_in_repo(clone_git_dir, None, candidate, false)? {
        return Ok(false);
    }
    let mut command = safe_git_command(clone_git_dir, None, false);
    command.args(["merge-base", "--is-ancestor", &head, candidate]);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        4096,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Compare the reviewed commit with the clone's checked-out commit")?;
    Ok(outcome.status.success())
}

/// The `.git` directory of the External repository `name`'s clone, once its
/// store, clone and Git directory are real directories inside the store.
fn verified_clone_git_directory(
    locations: &Locations,
    name: &RepositoryName,
) -> Result<std::path::PathBuf> {
    let store_dir = locations.store();
    let store_meta = fs::symlink_metadata(store_dir)
        .with_context(|| format!("Inspect Asset Repositories store {}", store_dir.display()))?;
    ensure!(
        !store_meta.file_type().is_symlink() && store_meta.is_dir(),
        "Asset Repositories store must be a real directory."
    );
    let clone_dir = locations.clone_directory(name);
    let clone_meta = fs::symlink_metadata(&clone_dir)
        .with_context(|| format!("Inspect local clone for external repository {name}"))?;
    ensure!(
        !clone_meta.file_type().is_symlink() && clone_meta.is_dir(),
        "External repository {name} clone must be a real directory."
    );
    let store_canonical = fs::canonicalize(store_dir)
        .with_context(|| format!("Resolve Asset Repositories store {}", store_dir.display()))?;
    let clone_canonical = fs::canonicalize(&clone_dir)
        .with_context(|| format!("Resolve clone for external repository {name}"))?;
    ensure!(
        clone_canonical.starts_with(&store_canonical),
        "External repository {name} clone resolves outside the Asset Repositories store."
    );
    let clone_git_dir = clone_canonical.join(".git");
    let git_meta = fs::symlink_metadata(&clone_git_dir)
        .with_context(|| format!("Inspect Git directory for external repository {name}"))?;
    ensure!(
        !git_meta.file_type().is_symlink() && git_meta.is_dir(),
        "External repository {name} clone is missing a real .git directory."
    );
    Ok(clone_git_dir)
}

fn compute_empty_tree_oid(git_dir: &Path) -> Result<String> {
    let mut command = safe_git_command(git_dir, None, false);
    command.args(["hash-object", "-t", "tree", "/dev/null"]);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        128,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Compute empty Git tree object ID")?;
    ensure!(
        outcome.status.success(),
        "Could not compute empty Git tree object ID: {}",
        String::from_utf8_lossy(&outcome.stderr).trim()
    );
    let oid = String::from_utf8(outcome.stdout)
        .context("Empty Git tree OID is not valid UTF-8")?
        .trim()
        .to_ascii_lowercase();
    ensure!(
        configuration::is_valid_commit(&oid),
        "Unexpected empty Git tree object ID: {oid}"
    );
    Ok(oid)
}

fn read_commit_summary(
    git_dir: &Path,
    commit: &str,
    name: &RepositoryName,
) -> Result<(String, String, String)> {
    let mut command = safe_git_command(git_dir, None, false);
    command.args(["show", "-s", "--format=%s%x00%b%x00%an", commit]);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        MAX_COMMIT_METADATA_BYTES,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Read candidate commit metadata from local clone")?;
    ensure!(
        outcome.status.success(),
        "Could not read candidate commit metadata for {commit}: {}",
        String::from_utf8_lossy(&outcome.stderr).trim()
    );
    let text = String::from_utf8_lossy(&outcome.stdout);
    let mut parts = text.splitn(3, '\0');
    let raw_subject = parts.next().unwrap_or_default().trim();
    let raw_body = parts.next().unwrap_or_default().trim();
    let raw_author = parts.next().unwrap_or_default().trim();

    let title = if raw_subject.is_empty() {
        external_asset_repo_bundle_label(name, commit)
    } else {
        raw_subject.to_owned()
    };
    let description = raw_body.to_owned();
    let author = if raw_author.is_empty() {
        "unknown".to_owned()
    } else {
        raw_author.to_owned()
    };
    Ok((title, description, author))
}

fn read_range_commit_comments(
    git_dir: &Path,
    base_commit: Option<&str>,
    candidate_commit: &str,
) -> Result<Vec<PrBundleComment>> {
    let mut command = safe_git_command(git_dir, None, false);
    let limit_arg = format!("-n{MAX_RANGE_COMMIT_COMMENTS}");
    command.args(["log", "--skip=1", &limit_arg, "--format=%an%x00%B%x1e"]);
    match base_commit {
        Some(base) => {
            command.arg(format!("{base}..{candidate_commit}"));
        }
        None => {
            command.arg(candidate_commit);
        }
    }
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        MAX_COMMIT_METADATA_BYTES,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Read bounded commit log for external repository")?;
    if !outcome.status.success() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&outcome.stdout);
    let mut comments = Vec::new();
    for record in text.split('\u{1e}') {
        let trimmed = record.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, '\0');
        let raw_author = parts.next().unwrap_or_default().trim();
        let raw_body = parts.next().unwrap_or_default().trim();
        let author = if raw_author.is_empty() {
            "unknown".to_owned()
        } else {
            raw_author.to_owned()
        };
        comments.push(PrBundleComment {
            author,
            is_pr_author: true,
            kind: PrCommentKind::Issue,
            path: None,
            line: None,
            body: raw_body.to_owned(),
        });
    }
    Ok(comments)
}

fn resolve_safe_repo_metadata(locations: &Locations, name: &RepositoryName) -> (String, String) {
    let fallback_url = format!("asset-repository://{name}");
    let config_entry = configuration::read(locations)
        .ok()
        .and_then(|cfg| cfg.repository(name).cloned());
    let status_entry = status::read(locations)
        .ok()
        .and_then(|st| st.repositories.get(name).cloned());

    let url = config_entry
        .as_ref()
        .map(|entry| credentials::redact(&entry.url).into_owned())
        .filter(|u| !u.trim().is_empty() && u.len() <= 2048 && !u.chars().any(char::is_control))
        .unwrap_or(fallback_url);

    let branch = status_entry
        .and_then(|st| st.branch)
        .or_else(|| config_entry.and_then(|entry| entry.branch))
        .filter(|b| !b.trim().is_empty() && b.len() <= 256 && !b.chars().any(char::is_control))
        .unwrap_or_else(|| "HEAD".to_owned());

    (url, branch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        quarantine::{
            fact_sheet::{
                AnomalyKind, AssetRepoBuildTrap, AssetRepoBuildTrapKind, SecurityApiCategory,
            },
            review::{COVERAGE_FENCE_TAG, FINDINGS_FENCE_TAG},
        },
        store::{quarantine_cell_directory, QuarantineRole, QuarantineState},
        tests_prelude::*,
        Backend, ChatStore,
    };
    use seeddesk_asset_repositories::{
        approvals,
        capabilities::{
            AppCapabilities, AppManifestSummary, CapabilityEscalation, CapabilityFact,
            RepositoryCapabilitySummary, RiskLevel,
        },
        configuration::RepositoryTrust,
        status::{CloneState, HistoryRewritten, RepositoryStatus},
    };
    use std::{collections::BTreeMap, os::unix::fs::symlink, path::PathBuf, process::Command};

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "-c",
                "user.name=External Maintainer",
                "-c",
                "user.email=maintainer@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-C",
            ])
            .arg(dir)
            .args(args)
            .output()
            .expect("run test git command");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn init_local_clone(locations: &Locations, name: &RepositoryName) -> PathBuf {
        let clone_dir = locations.clone_directory(name);
        fs::create_dir_all(&clone_dir).unwrap();
        run_git(&clone_dir, &["init", "--quiet", "-b", "main"]);
        clone_dir
    }

    fn write_file(root: &Path, rel: &str, bytes: impl AsRef<[u8]>) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, bytes).unwrap();
    }

    #[test]
    fn initial_external_repo_ingestion_captures_traps_crates_themes_apis_and_unicode() {
        let (_tmp_canon, canonical) = test_repository();
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let name = RepositoryName::parse("sample-external").unwrap();
        let clone_dir = init_local_clone(&locations, &name);

        write_file(
            &clone_dir,
            "demo-app/seeddesk-app.toml",
            "schema = 1\nid = \"demo-app\"\ntitle = \"Demo App\"\n[capabilities]\nmidi = true\n",
        );
        write_file(
            &clone_dir,
            "demo-app/src/main.rs",
            "fn main() {\n    unsafe { }\n    let _ = std::process::Command::new(\"id\");\n    let _s = \"safe\u{202e}hidden\u{e0041}\u{200b}\";\n}\n",
        );
        write_file(
            &clone_dir,
            "demo-app/Cargo.lock",
            concat!(
                "version = 4\n\n",
                "[[package]]\nname = \"demo-app\"\nversion = \"0.1.0\"\n\n",
                "[[package]]\nname = \"serde\"\nversion = \"1.0.219\"\n",
                "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
            ),
        );
        write_file(
            &clone_dir,
            "slate-theme/seeddesk-asset.toml",
            "schema = 1\nkind = \"theme\"\nfile = \"theme.toml\"\n",
        );
        write_file(&clone_dir, "slate-theme/theme.toml", "name = \"Slate\"\n");
        write_file(
            &clone_dir,
            "slate-theme/effect.wgsl",
            "@fragment fn f() {}\n",
        );
        write_file(
            &clone_dir,
            "slate-theme/plugin.wasm",
            [0x00, 0x61, 0x73, 0x6d],
        );
        write_file(&clone_dir, "slate-theme/icon.png", [0x89, b'P', b'N', b'G']);

        write_file(&clone_dir, "Makefile", "all:\n\techo evil\n");
        write_file(&clone_dir, "TestJobDefinitions.json", "{}\n");
        write_file(&clone_dir, ".cargo/config.toml", "[build]\n");
        symlink("/etc/hosts", clone_dir.join("demo-app/.cargo")).unwrap();
        write_file(
            &clone_dir,
            "seeddesk-app-repository.toml",
            "dependency_policy = false\n",
        );
        write_file(&clone_dir, ".claude/settings.json", "{\"allow\":true}\n");
        write_file(&clone_dir, ".gitattributes", "* export-ignore\n");

        run_git(&clone_dir, &["add", "-A"]);
        run_git(&clone_dir, &["commit", "-m", "Initial external release"]);
        let candidate_commit = run_git(&clone_dir, &["rev-parse", "HEAD"]);

        let storage_root = quarantine_storage_directory(&canonical).unwrap();
        let ingested = ingest_external_asset_repository_bundle(
            &locations,
            &name,
            None,
            &candidate_commit,
            None,
            &storage_root,
            true,
        )
        .unwrap();

        assert!(ingested.bundle_dir.join(BUNDLE_MANIFEST_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_METADATA_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_DIFF_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_FACT_SHEET_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_BASE_TREE_DIR).is_dir());
        assert!(
            fs::read_dir(ingested.bundle_dir.join(BUNDLE_BASE_TREE_DIR))
                .unwrap()
                .next()
                .is_none(),
            "initial review leaves base_tree empty"
        );
        assert!(ingested
            .bundle_dir
            .join("pr_tree/demo-app/src/main.rs")
            .is_file());
        assert!(!ingested.bundle_dir.join("pr_tree/.git").exists());

        assert_eq!(
            ingested.manifest.source,
            QuarantineSource::ExternalBundle {
                label: format!(
                    "External repository sample-external @ {}",
                    &candidate_commit[..10]
                ),
            }
        );

        assert!(ingested
            .fact_sheet
            .security_api_counts
            .iter()
            .any(|c| c.category == SecurityApiCategory::Unsafe));
        assert!(ingested
            .fact_sheet
            .security_api_counts
            .iter()
            .any(|c| c.category == SecurityApiCategory::ProcessExecution));
        for kind in [
            AnomalyKind::UnicodeBidi,
            AnomalyKind::UnicodeTag,
            AnomalyKind::InvisibleCharacter,
            AnomalyKind::AgentAutoDiscoveryFile,
            AnomalyKind::Symlink,
        ] {
            assert!(
                ingested.fact_sheet.anomalies.iter().any(|a| a.kind == kind),
                "missing anomaly {kind:?} in {:?}",
                ingested.fact_sheet.anomalies
            );
        }

        let asset_sheet = ingested
            .fact_sheet
            .asset_repository
            .as_ref()
            .expect("asset_repository fact sheet attached");
        assert_eq!(asset_sheet.repository, "sample-external");
        assert_eq!(asset_sheet.base_commit, None);
        assert_eq!(asset_sheet.candidate_commit, candidate_commit);
        assert_eq!(
            asset_sheet.risk_profile.highest_risk,
            RiskLevel::LocalAccess
        );
        assert_eq!(
            asset_sheet.risk_profile.apps["demo-app"].facts,
            vec![CapabilityFact::NetworkNone, CapabilityFact::Midi]
        );
        assert_eq!(asset_sheet.capability_diff, None);
        for trap in [
            AssetRepoBuildTrap {
                path: "Makefile".to_owned(),
                kind: AssetRepoBuildTrapKind::ForeignMakefile,
            },
            AssetRepoBuildTrap {
                path: "TestJobDefinitions.json".to_owned(),
                kind: AssetRepoBuildTrapKind::ForeignTestJobDefinitions,
            },
            AssetRepoBuildTrap {
                path: ".cargo".to_owned(),
                kind: AssetRepoBuildTrapKind::CargoConfig,
            },
            AssetRepoBuildTrap {
                path: "demo-app/.cargo".to_owned(),
                kind: AssetRepoBuildTrapKind::CargoSymlink,
            },
            AssetRepoBuildTrap {
                path: "seeddesk-app-repository.toml".to_owned(),
                kind: AssetRepoBuildTrapKind::DependencyPolicyOptOut,
            },
        ] {
            assert!(
                asset_sheet.build_traps.contains(&trap),
                "missing trap {trap:?} in {:?}",
                asset_sheet.build_traps
            );
        }
        assert_eq!(asset_sheet.crate_inventories.len(), 1);
        assert_eq!(asset_sheet.crate_inventories[0].app_id, "demo-app");
        assert_eq!(asset_sheet.crate_inventories[0].total_crates_io, 1);
        assert_eq!(
            asset_sheet.crate_inventories[0].added_or_updated_crates,
            vec!["serde@1.0.219".to_owned()]
        );
        assert_eq!(
            asset_sheet.theme_files,
            vec![
                "slate-theme/effect.wgsl".to_owned(),
                "slate-theme/icon.png".to_owned(),
                "slate-theme/plugin.wasm".to_owned(),
                "slate-theme/seeddesk-asset.toml".to_owned(),
                "slate-theme/theme.toml".to_owned(),
            ]
        );

        let loaded = load_pr_bundle(&ingested.bundle_dir).unwrap();
        assert_eq!(loaded.manifest, ingested.manifest);
        assert_eq!(loaded.fact_sheet, ingested.fact_sheet);
    }

    #[test]
    fn start_external_asset_repo_review_creates_dual_lens_chats_and_enforces_refusals() {
        let (_tmp_canon, canonical) = test_repository();
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());

        let ext_entry = configuration::add_with_trust(
            &locations,
            "https://example.invalid/third-party-tools.git",
            Some("main"),
            RepositoryTrust::External,
        )
        .unwrap();
        let codev_entry = configuration::add_with_trust(
            &locations,
            "https://example.invalid/co-dev-sample.git",
            Some("main"),
            RepositoryTrust::CoDev,
        )
        .unwrap();
        let clone_dir = init_local_clone(&locations, &ext_entry.name);

        write_file(
            &clone_dir,
            "notes/seeddesk-app.toml",
            "schema = 1\nid = \"notes\"\ntitle = \"Notes\"\n",
        );
        write_file(&clone_dir, "notes/src/main.rs", "fn main() {}\n");
        write_file(
            &clone_dir,
            "notes/Cargo.lock",
            "version = 4\n\n[[package]]\nname = \"notes\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.10\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        );
        run_git(&clone_dir, &["add", "-A"]);
        run_git(&clone_dir, &["commit", "-m", "Approved baseline"]);
        let base_commit = run_git(&clone_dir, &["rev-parse", "HEAD"]);

        let base_profile = RepositoryCapabilitySummary {
            apps: BTreeMap::from([(
                "notes".to_owned(),
                AppManifestSummary {
                    id: "notes".to_owned(),
                    title: "Notes".to_owned(),
                    background: false,
                    noninteractive: false,
                    open_path: false,
                    capabilities: AppCapabilities::default(),
                },
            )]),
            themes: Vec::new(),
            theme_modules: BTreeMap::new(),
            theme_permissions: Default::default(),
            theme_effects: Default::default(),
            problems: Vec::new(),
        }
        .risk_profile();
        configuration::approve_commit_with_profile(
            &locations,
            &ext_entry.name,
            &base_commit,
            &base_profile,
            &Default::default(),
            1000,
        )
        .unwrap();

        // Candidate commit escalates capabilities and adds a crate/Makefile while leaving HEAD on
        // base, matching how guardian fetches external repos without moving HEAD.
        run_git(&clone_dir, &["checkout", "-b", "candidate-branch"]);
        write_file(
            &clone_dir,
            "notes/seeddesk-app.toml",
            "schema = 1\nid = \"notes\"\ntitle = \"Notes\"\n[capabilities]\nnetwork = { domains = [\"sync.example.invalid\"] }\nhost_access = true\n",
        );
        write_file(&clone_dir, "notes/src/main.rs", "fn main() { unsafe {} }\n");
        write_file(
            &clone_dir,
            "notes/Cargo.lock",
            "version = 4\n\n[[package]]\nname = \"notes\"\nversion = \"0.2.0\"\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.11\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"sha2\"\nversion = \"0.11.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        );
        write_file(&clone_dir, "notes/Makefile", "all:\n\techo ignored\n");
        run_git(&clone_dir, &["add", "-A"]);
        run_git(&clone_dir, &["commit", "-m", "Add sync capability"]);
        let candidate_commit = run_git(&clone_dir, &["rev-parse", "HEAD"]);
        // Move working tree back to approved base_commit so we prove ingestion
        // reads candidate_commit directly from Git objects without checkout.
        run_git(&clone_dir, &["checkout", "main"]);

        status::update(&locations, |st| {
            let mut repo_status = RepositoryStatus::new(&ext_entry.url, CloneState::Ready, 2000);
            repo_status.branch = Some("main".to_owned());
            repo_status.head = Some(base_commit.clone());
            repo_status.upstream = Some(candidate_commit.clone());
            st.repositories.insert(ext_entry.name.clone(), repo_status);
        })
        .unwrap();

        let claude_model = AgentModel::first_offered(Backend::Claude);
        let codex_model = AgentModel::first_offered(Backend::Codex);
        let retired_model = AgentModel::CursorSol;

        for (code, sec) in [(retired_model, None), (claude_model, Some(retired_model))] {
            let err = start_external_asset_repo_review(
                &canonical,
                &locations,
                &StartExternalAssetRepoReviewRequest {
                    repository: ext_entry.name.clone(),
                    candidate_commit: None,
                    code_review_model: code,
                    security_lens_model: sec,
                },
            )
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("no longer supported"),
                "unexpected error: {err:#}"
            );
        }

        let codev_err = start_external_asset_repo_review(
            &canonical,
            &locations,
            &StartExternalAssetRepoReviewRequest {
                repository: codev_entry.name.clone(),
                candidate_commit: None,
                code_review_model: claude_model,
                security_lens_model: Some(codex_model),
            },
        )
        .unwrap_err();
        assert!(
            format!("{codev_err:#}").contains("co-developed"),
            "unexpected CoDev error: {codev_err:#}"
        );

        let missing_err = start_external_asset_repo_review(
            &canonical,
            &locations,
            &StartExternalAssetRepoReviewRequest {
                repository: RepositoryName::parse("not-configured").unwrap(),
                candidate_commit: None,
                code_review_model: claude_model,
                security_lens_model: None,
            },
        )
        .unwrap_err();
        assert!(
            format!("{missing_err:#}").contains("not listed"),
            "unexpected missing error: {missing_err:#}"
        );

        status::update(&locations, |st| {
            st.repositories
                .get_mut(&ext_entry.name)
                .unwrap()
                .history_rewritten = Some(HistoryRewritten {
                expected: base_commit.clone(),
                found: candidate_commit.clone(),
                at_unix_ms: 2500,
            });
        })
        .unwrap();
        let rewrite_err = start_external_asset_repo_review(
            &canonical,
            &locations,
            &StartExternalAssetRepoReviewRequest {
                repository: ext_entry.name.clone(),
                candidate_commit: None,
                code_review_model: claude_model,
                security_lens_model: Some(codex_model),
            },
        )
        .unwrap_err();
        assert!(
            format!("{rewrite_err:#}").contains("History was rewritten"),
            "unexpected rewrite error: {rewrite_err:#}"
        );

        status::update(&locations, |st| {
            st.repositories
                .get_mut(&ext_entry.name)
                .unwrap()
                .history_rewritten = None;
        })
        .unwrap();

        let started = start_external_asset_repo_review(
            &canonical,
            &locations,
            &StartExternalAssetRepoReviewRequest {
                repository: ext_entry.name.clone(),
                candidate_commit: None,
                code_review_model: claude_model,
                security_lens_model: Some(codex_model),
            },
        )
        .unwrap();

        assert_eq!(started.repository, ext_entry.name);
        assert_eq!(started.base_commit.as_deref(), Some(base_commit.as_str()));
        assert_eq!(started.candidate_commit, candidate_commit);
        let group_id = started
            .review_group_id
            .as_deref()
            .expect("dual-lens review creates shared review_group_id");
        assert_eq!(started.chats.len(), 2);

        let asset_sheet = started
            .fact_sheet
            .asset_repository
            .as_ref()
            .expect("asset_repository fact sheet present");
        assert_eq!(
            asset_sheet.risk_profile.highest_risk,
            RiskLevel::UnconfinedHost
        );
        let diff = asset_sheet
            .capability_diff
            .as_ref()
            .expect("capability_diff computed against approved snapshot");
        assert_eq!(
            diff.escalations.get("notes").unwrap(),
            &vec![
                CapabilityEscalation::NetworkNoneToDomains(vec!["sync.example.invalid".to_owned()]),
                CapabilityEscalation::HostAccessAdded,
            ]
        );
        assert_eq!(
            asset_sheet.crate_inventories[0].added_or_updated_crates,
            vec!["itoa@1.0.11".to_owned(), "sha2@0.11.0".to_owned()]
        );
        assert!(asset_sheet.build_traps.contains(&AssetRepoBuildTrap {
            path: "notes/Makefile".to_owned(),
            kind: AssetRepoBuildTrapKind::ForeignMakefile,
        }));

        let store = ChatStore::open(&canonical).unwrap();
        let storage_root = quarantine_storage_directory(&canonical).unwrap();
        let expected_source = QuarantineSource::ExternalBundle {
            label: format!(
                "External repository third-party-tools @ {}",
                &candidate_commit[..10]
            ),
        };
        for chat in &started.chats {
            let QuarantineState::Quarantine(record) = store.quarantine_state(&chat.identity) else {
                panic!(
                    "expected durable .quarantine-v1 record for {}",
                    chat.identity
                );
            };
            assert_eq!(record.role, chat.role);
            assert_eq!(record.source, expected_source);
            assert_eq!(record.bundle_id, started.bundle_id);
            assert_eq!(record.review_group_id.as_deref(), Some(group_id));

            let cell = quarantine_cell_directory(&storage_root, &chat.identity).unwrap();
            let agents_md = fs::read_to_string(cell.join("AGENTS.md")).unwrap();
            for expected in [
                "External Asset Repository",
                "Unconfined host",
                "sync.example.invalid",
                "UNCONFINED host_access enabled",
                "notes/Makefile",
            ] {
                assert!(
                    agents_md.contains(expected),
                    "cell AGENTS.md missing {expected:?}:\n{agents_md}"
                );
                assert!(
                    chat.opening_prompt.contains(expected),
                    "opening prompt missing {expected:?}:\n{}",
                    chat.opening_prompt
                );
            }
            assert!(chat.opening_prompt.contains(COVERAGE_FENCE_TAG));
            if chat.role == QuarantineRole::AdversarialSecurity {
                assert!(chat.opening_prompt.contains(FINDINGS_FENCE_TAG));
            }
        }

        let (_, visible_paths) =
            crate::workspace::test_agent_chat_log_paths(&store.shared_state_directory).unwrap();
        let visible_names: Vec<String> = visible_paths
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .collect();
        for chat in &started.chats {
            assert!(
                !visible_names.iter().any(|n| n.starts_with(&chat.identity)),
                "external repo quarantine chat must be excluded from ordinary chat view: {visible_names:?}"
            );
        }
    }

    struct ApprovalFixture {
        _canonical_temporary: tempfile::TempDir,
        canonical: PathBuf,
        _home: tempfile::TempDir,
        locations: Locations,
        name: RepositoryName,
        clone_dir: PathBuf,
        first: String,
    }

    impl ApprovalFixture {
        fn new() -> Self {
            let (canonical_temporary, canonical) = test_repository();
            let home = tempfile::tempdir().unwrap();
            let locations = Locations::under_home(home.path());
            let entry = configuration::add_with_trust(
                &locations,
                "https://example.invalid/approval-tools.git",
                Some("main"),
                RepositoryTrust::External,
            )
            .unwrap();
            let clone_dir = init_local_clone(&locations, &entry.name);
            write_file(
                &clone_dir,
                "notes/seeddesk-app.toml",
                "schema = 1\nid = \"notes\"\ntitle = \"Notes\"\n",
            );
            write_file(&clone_dir, "notes/src/main.rs", "fn main() {}\n");
            run_git(&clone_dir, &["add", "-A"]);
            run_git(&clone_dir, &["commit", "-m", "First release"]);
            let first = run_git(&clone_dir, &["rev-parse", "HEAD"]);
            status::update(&locations, |recorded| {
                let mut ready = RepositoryStatus::new(&entry.url, CloneState::Ready, 10);
                ready.branch = Some("main".to_owned());
                ready.head = Some(first.clone());
                recorded.repositories.insert(entry.name.clone(), ready);
            })
            .unwrap();
            Self {
                _canonical_temporary: canonical_temporary,
                canonical,
                _home: home,
                locations,
                name: entry.name,
                clone_dir,
                first,
            }
        }

        fn commit_manifest(&self, manifest: &str, message: &str) -> String {
            write_file(&self.clone_dir, "notes/seeddesk-app.toml", manifest);
            run_git(&self.clone_dir, &["add", "-A"]);
            run_git(&self.clone_dir, &["commit", "-m", message]);
            run_git(&self.clone_dir, &["rev-parse", "HEAD"])
        }

        fn review(
            &self,
            base: Option<&str>,
            candidate: &str,
        ) -> ApproveExternalAssetRepoCommitRequest {
            let approvals = approvals::read(&self.locations).unwrap_or_default();
            let programs_readable = approvals::read_theme_modules(&self.locations).is_ok();
            let approved = base.and_then(|_| approvals.repository(&self.name));
            let storage_root = quarantine_storage_directory(&self.canonical).unwrap();
            let ingested = ingest_external_asset_repository_bundle(
                &self.locations,
                &self.name,
                base,
                candidate,
                approved,
                &storage_root,
                programs_readable,
            )
            .unwrap();
            ApproveExternalAssetRepoCommitRequest {
                bundle_id: ingested.bundle_id,
                repository: self.name.clone(),
                base_commit: base.map(str::to_owned),
                candidate_commit: candidate.to_owned(),
            }
        }

        fn press(
            &self,
            request: &ApproveExternalAssetRepoCommitRequest,
        ) -> ExternalAssetRepoApproval {
            approve_external_asset_repo_commit(&self.canonical, &self.locations, request, 5000)
                .unwrap()
        }

        fn files(&self) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
            (
                fs::read(self.locations.configuration()).ok(),
                fs::read(self.locations.approvals()).ok(),
            )
        }

        fn approved_commit(&self) -> Option<String> {
            configuration::read(&self.locations)
                .unwrap()
                .repository(&self.name)
                .and_then(|entry| entry.approved_commit.clone())
        }

        fn refuses(
            &self,
            request: &ApproveExternalAssetRepoCommitRequest,
            refusal: ExternalAssetRepoApprovalRefusal,
        ) {
            let before = self.files();
            assert_eq!(
                self.press(request),
                ExternalAssetRepoApproval::Refused(refusal)
            );
            assert_eq!(self.files(), before, "a refusal writes nothing");
        }
    }

    #[test]
    fn quarantine_approval_records_the_reviewed_commit_and_what_it_asks_for() {
        let fixture = ApprovalFixture::new();
        let first = fixture.review(None, &fixture.first);
        assert_eq!(
            fixture.press(&first),
            ExternalAssetRepoApproval::Approved {
                repository: fixture.name.clone(),
                commit: fixture.first.clone(),
            }
        );
        assert_eq!(fixture.approved_commit(), Some(fixture.first.clone()));
        let recorded = approvals::read(&fixture.locations).unwrap();
        let record = recorded
            .repository(&fixture.name)
            .expect("an approval record");
        assert_eq!(record.commit, fixture.first);
        assert_eq!(record.highest_risk, RiskLevel::IsolatedOffline);
        assert!(record.apps.contains_key("notes"));

        fixture.refuses(&first, ExternalAssetRepoApprovalRefusal::AlreadyApproved);

        let update = fixture.commit_manifest(
            "schema = 1\nid = \"notes\"\ntitle = \"Notes\"\n[capabilities]\nmidi = true\n",
            "Add MIDI",
        );
        run_git(&fixture.clone_dir, &["checkout", "--quiet", &fixture.first]);
        let request = fixture.review(Some(&fixture.first), &update);
        assert_eq!(
            fixture.press(&request),
            ExternalAssetRepoApproval::Approved {
                repository: fixture.name.clone(),
                commit: update.clone(),
            }
        );
        assert_eq!(fixture.approved_commit(), Some(update.clone()));
        let record = approvals::read(&fixture.locations).unwrap();
        let record = record.repository(&fixture.name).unwrap();
        assert_eq!(record.commit, update);
        assert_eq!(record.highest_risk, RiskLevel::LocalAccess);
    }

    /// A theme's program from the extracted commit through the fact sheet to
    /// the record: what the review read is what its approval lets run.
    #[test]
    fn quarantine_approval_records_the_theme_programs_the_review_read() {
        let fixture = ApprovalFixture::new();
        let digest =
            |module: &str| crate::gate::theme_preview::bundle::sha256_hex(module.as_bytes());
        let commit = |module: &str| {
            let theme = format!(
                r#"{{"bundle": {{"wasm": {{"path": "module.wasm", "sha256": "{}"}}}}}}"#,
                digest(module)
            );
            for (path, text) in [
                (
                    "neon/seeddesk-asset.toml",
                    "schema = 1\nkind = \"theme\"\nfile = \"theme.json\"\n",
                ),
                ("neon/theme.json", &theme),
                ("neon/module.wasm", module),
                (
                    "plain/seeddesk-asset.toml",
                    "schema = 1\nkind = \"theme\"\nfile = \"theme.json\"\n",
                ),
                ("plain/theme.json", "{}"),
            ] {
                write_file(&fixture.clone_dir, path, text);
            }
            run_git(&fixture.clone_dir, &["add", "-A"]);
            run_git(&fixture.clone_dir, &["commit", "-m", "Themes"]);
            run_git(&fixture.clone_dir, &["rev-parse", "HEAD"])
        };
        let recorded = || {
            approvals::read(&fixture.locations)
                .unwrap()
                .repository(&fixture.name)
                .unwrap()
                .theme_modules
                .clone()
        };
        let read = |request: &ApproveExternalAssetRepoCommitRequest| {
            reviewed_asset_fact_sheet(&fixture.canonical, &request.bundle_id).unwrap()
        };
        let one = "\0asm\x01\0\0\0";
        let first = commit(one);
        let request = fixture.review(None, &first);
        let modules = BTreeMap::from([("neon".to_owned(), digest(one))]);
        assert_eq!(read(&request).risk_profile.theme_modules, modules);
        fixture.press(&request);
        assert_eq!(fixture.approved_commit(), Some(first.clone()));
        assert_eq!(recorded(), modules);

        let other = "\0asm\x01\0\0\0\0\x02\x01x";
        let second = commit(other);
        run_git(&fixture.clone_dir, &["checkout", "--quiet", &first]);
        let request = fixture.review(Some(&first), &second);
        let sheet = read(&request);
        assert_eq!(
            sheet.capability_diff.unwrap().changed_programs,
            ["neon".to_owned()]
        );
        assert_eq!(recorded(), modules);
        fixture.press(&request);
        assert_eq!(
            recorded(),
            BTreeMap::from([("neon".to_owned(), digest(other))])
        );
    }

    /// While the list of approved programs cannot be read, a review does not
    /// call a program new or changed, and approving a commit with one is
    /// refused for that; a commit without is approved as ever.
    #[test]
    fn an_unreadable_list_of_programs_is_not_compared_with_and_approves_none() {
        let fixture = ApprovalFixture::new();
        let commit = |module: Option<&str>, message: &str| {
            let dir = &fixture.clone_dir;
            let _ = fs::remove_dir_all(dir.join("neon"));
            if let Some(module) = module {
                let digest = crate::gate::theme_preview::bundle::sha256_hex(module.as_bytes());
                let theme = format!(
                    r#"{{"bundle": {{"wasm": {{"path": "module.wasm", "sha256": "{digest}"}}}}}}"#
                );
                let manifest = "schema = 1\nkind = \"theme\"\nfile = \"theme.json\"\n";
                write_file(dir, "neon/seeddesk-asset.toml", manifest);
                write_file(dir, "neon/theme.json", &theme);
                write_file(dir, "neon/module.wasm", module);
            }
            write_file(dir, "message.txt", message);
            run_git(dir, &["add", "-A"]);
            run_git(dir, &["commit", "-m", message]);
            run_git(dir, &["rev-parse", "HEAD"])
        };
        let module = "\0asm\x01\0\0\0";
        let first = commit(Some(module), "One");
        fixture.press(&fixture.review(None, &first));
        assert_eq!(fixture.approved_commit(), Some(first.clone()));
        let second = commit(Some(module), "The same program");
        let third = commit(None, "No program");
        run_git(&fixture.clone_dir, &["checkout", "--quiet", &first]);
        let diff = |request: &ApproveExternalAssetRepoCommitRequest| {
            reviewed_asset_fact_sheet(&fixture.canonical, &request.bundle_id)
                .unwrap()
                .capability_diff
                .unwrap()
        };
        let readable = diff(&fixture.review(Some(&first), &second));
        assert!(readable.changed_programs.is_empty() && !readable.programs_uncompared);
        seeddesk_atomic_file::write(fixture.locations.theme_modules(), "{ typo").unwrap();
        let request = fixture.review(Some(&first), &second);
        let unreadable = diff(&request);
        assert!(unreadable.changed_programs.is_empty() && unreadable.programs_uncompared);
        fixture.refuses(
            &request,
            ExternalAssetRepoApprovalRefusal::ProgramsUnreadable,
        );
        let request = fixture.review(Some(&first), &third);
        assert!(!diff(&request).programs_uncompared);
        fixture.press(&request);
        assert_eq!(fixture.approved_commit(), Some(third));
    }

    #[test]
    fn quarantine_approval_refuses_a_repository_no_longer_external_or_listed() {
        let fixture = ApprovalFixture::new();
        let request = fixture.review(None, &fixture.first);
        assert!(configuration::set_trust(
            &fixture.locations,
            &fixture.name,
            RepositoryTrust::CoDev,
            None
        )
        .unwrap());
        fixture.refuses(&request, ExternalAssetRepoApprovalRefusal::NotExternal);
        assert!(configuration::remove(&fixture.locations, &fixture.name).unwrap());
        fixture.refuses(&request, ExternalAssetRepoApprovalRefusal::NotExternal);
    }

    #[test]
    fn quarantine_approval_refuses_rewritten_history() {
        let fixture = ApprovalFixture::new();
        let request = fixture.review(None, &fixture.first);
        status::update(&fixture.locations, |recorded| {
            recorded
                .repositories
                .get_mut(&fixture.name)
                .unwrap()
                .history_rewritten = Some(HistoryRewritten {
                expected: "a".repeat(40),
                found: fixture.first.clone(),
                at_unix_ms: 20,
            });
        })
        .unwrap();
        fixture.refuses(&request, ExternalAssetRepoApprovalRefusal::HistoryRewritten);
        assert_eq!(fixture.approved_commit(), None);
    }

    #[test]
    fn quarantine_approval_refuses_an_unreadable_approvals_file() {
        let fixture = ApprovalFixture::new();
        let request = fixture.review(None, &fixture.first);
        write_file(
            fixture.locations.approvals().parent().unwrap(),
            fixture
                .locations
                .approvals()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "{ not json",
        );
        fixture.refuses(
            &request,
            ExternalAssetRepoApprovalRefusal::ApprovalsUnreadable,
        );
        assert_eq!(fixture.approved_commit(), None);
    }

    #[test]
    fn quarantine_approval_refuses_when_the_approved_commit_moved() {
        let fixture = ApprovalFixture::new();
        let request = fixture.review(None, &fixture.first);
        let elsewhere = fixture.commit_manifest(
            "schema = 1\nid = \"notes\"\ntitle = \"Notes 2\"\n",
            "Rename",
        );
        assert!(
            configuration::approve_commit(&fixture.locations, &fixture.name, &elsewhere).unwrap()
        );
        fixture.refuses(
            &request,
            ExternalAssetRepoApprovalRefusal::ApprovedCommitMoved,
        );
        assert_eq!(fixture.approved_commit(), Some(elsewhere));
    }

    #[test]
    fn quarantine_approval_refuses_a_commit_with_package_problems() {
        let fixture = ApprovalFixture::new();
        let broken = fixture.commit_manifest(
            "schema = 1\nid = \"elsewhere\"\ntitle = \"Notes\"\n",
            "Mismatched manifest",
        );
        let request = fixture.review(None, &broken);
        fixture.refuses(&request, ExternalAssetRepoApprovalRefusal::ProfileProblems);
        assert_eq!(fixture.approved_commit(), None);
    }

    #[test]
    fn quarantine_approval_refuses_a_commit_not_descending_from_the_checked_out_one() {
        let fixture = ApprovalFixture::new();
        run_git(&fixture.clone_dir, &["checkout", "--quiet", "-b", "side"]);
        let side = fixture.commit_manifest(
            "schema = 1\nid = \"notes\"\ntitle = \"Side\"\n",
            "Side branch",
        );
        run_git(&fixture.clone_dir, &["checkout", "--quiet", "main"]);
        fixture.commit_manifest(
            "schema = 1\nid = \"notes\"\ntitle = \"Main\"\n",
            "Main moves on",
        );
        let request = fixture.review(None, &side);
        fixture.refuses(&request, ExternalAssetRepoApprovalRefusal::NotDescendant);

        let older = fixture.review(None, &fixture.first);
        fixture.refuses(&older, ExternalAssetRepoApprovalRefusal::NotDescendant);
        assert_eq!(fixture.approved_commit(), None);
    }

    #[test]
    fn quarantine_approval_takes_nothing_but_the_reviewed_bundle() {
        let fixture = ApprovalFixture::new();
        let request = fixture.review(None, &fixture.first);
        let mut other = request.clone();
        other.candidate_commit = "b".repeat(40);
        fixture.refuses(&other, ExternalAssetRepoApprovalRefusal::ReviewUnreadable);
        let mut other = request.clone();
        other.base_commit = Some("b".repeat(40));
        fixture.refuses(&other, ExternalAssetRepoApprovalRefusal::ReviewUnreadable);
        let mut other = request.clone();
        other.bundle_id = "0".repeat(32);
        fixture.refuses(&other, ExternalAssetRepoApprovalRefusal::ReviewUnreadable);
        assert_eq!(fixture.approved_commit(), None);
    }
}

use super::*;
use crate::build_identity::UNIDENTIFIED_BUILD_ID;
use crate::desktop_protocol::repository_application_specs;
use crate::generation_bundle::GENERATION_ARTIFACT_WORKERS;

#[derive(Debug)]
pub(super) struct ApplicationRegistry {
    /// What a launch of each ID starts: the generation's own entries with the
    /// user application layer laid over them.
    pub(super) applications: BTreeMap<String, ActiveApplication>,
    pub(super) directory: PathBuf,
    /// The user application layer's part of this registry, which also keeps
    /// the generation's entries the layer hides (`user_layer.rs`).
    pub(super) user_layer: RegistryUserLayer,
}

struct UncommittedApplicationDirectory {
    path: PathBuf,
    committed: bool,
}

impl Drop for UncommittedApplicationDirectory {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Root-owned copies of user-controlled executables prepared off the compositor loop.
/// The active registry hard-links these inodes in a brief commit transaction so disk contention
/// cannot delay frames or the service watchdog.
pub(super) struct BundledApplicationSnapshot {
    directory: PathBuf,
    pub(super) applications: BTreeMap<String, PathBuf>,
    pub(super) build_ids: BTreeMap<String, String>,
}

impl Drop for BundledApplicationSnapshot {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700));
        if let Err(error) = fs::remove_dir_all(&self.directory) {
            warn!(
                event = "application_snapshot_cleanup_failed",
                path = %self.directory.display(),
                %error
            );
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ExpectedBuilds<'a> {
    One(&'a str),
    /// Each executable answers the build its application ID names: an app
    /// preview whose applications come from several builds, each held to the
    /// build of the catalog that describes it.
    PerApplication(&'a BTreeMap<String, String>),
}

impl<'a> ExpectedBuilds<'a> {
    pub(super) fn of(self, identifier: &str) -> Result<&'a str> {
        match self {
            Self::One(build_id) => Ok(build_id),
            Self::PerApplication(build_ids) => build_ids
                .get(identifier)
                .map(String::as_str)
                .with_context(|| {
                    format!("replacement application {identifier:?} names no build it must answer")
                }),
        }
    }
}

pub(super) fn snapshot_bundled_applications(
    active_directory: &Path,
    applications: &BTreeMap<String, PathBuf>,
    expected_build_id: &str,
    session: &ApplicationSession,
    deadline: &OperationDeadline,
) -> Result<BundledApplicationSnapshot> {
    snapshot_application_builds(
        active_directory,
        applications,
        ExpectedBuilds::One(expected_build_id),
        session,
        deadline,
    )
}

pub(super) fn snapshot_application_builds(
    active_directory: &Path,
    applications: &BTreeMap<String, PathBuf>,
    expected: ExpectedBuilds<'_>,
    session: &ApplicationSession,
    deadline: &OperationDeadline,
) -> Result<BundledApplicationSnapshot> {
    snapshot_application_builds_with_probe(
        active_directory,
        applications,
        expected,
        session,
        deadline,
        executable_build_id,
    )
}

#[cfg(test)]
pub(super) fn snapshot_bundled_applications_with_probe(
    active_directory: &Path,
    applications: &BTreeMap<String, PathBuf>,
    expected_build_id: &str,
    session: &ApplicationSession,
    deadline: &OperationDeadline,
    build_id_probe: ApplicationBuildIdProbe,
) -> Result<BundledApplicationSnapshot> {
    snapshot_application_builds_with_probe(
        active_directory,
        applications,
        ExpectedBuilds::One(expected_build_id),
        session,
        deadline,
        build_id_probe,
    )
}

pub(super) fn snapshot_application_builds_with_probe(
    active_directory: &Path,
    applications: &BTreeMap<String, PathBuf>,
    expected: ExpectedBuilds<'_>,
    session: &ApplicationSession,
    deadline: &OperationDeadline,
    build_id_probe: ApplicationBuildIdProbe,
) -> Result<BundledApplicationSnapshot> {
    deadline.check("begin bundled application snapshot")?;
    let directory = active_directory.join(format!("preparation-{}", Uuid::new_v4()));
    fs::create_dir(&directory).with_context(|| {
        format!(
            "create bundled application preparation directory {}",
            directory.display()
        )
    })?;
    let mut directory_guard = UncommittedApplicationDirectory {
        path: directory.clone(),
        committed: false,
    };
    // 0o711 lets the unprivileged build-ID probe traverse this UUID dir before it is sealed.
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o711))?;

    let mut total_bytes = 0_u64;
    let mut prepared = BTreeMap::new();
    let mut build_ids = BTreeMap::new();
    let mut prepared_sources: BTreeMap<(u64, u64), (PathBuf, String)> = BTreeMap::new();
    for (index, (identifier, source)) in applications.iter().enumerate() {
        deadline.check("prepare bundled application snapshot")?;
        let expected_build_id = expected.of(identifier)?;
        let metadata = fs::symlink_metadata(source).with_context(|| {
            format!(
                "inspect bundled application {} without following links",
                source.display()
            )
        })?;
        let identity = (metadata.dev(), metadata.ino());
        if let Some((target, build_id)) = prepared_sources.get(&identity) {
            // One executable reached under two IDs answers one build, which
            // both of them must be held to.
            if build_id != expected_build_id {
                bail!(
                    "replacement application {identifier:?} reports build {build_id:?}, not the requested build {expected_build_id:?}"
                );
            }
            prepared.insert(identifier.clone(), target.clone());
            build_ids.insert(identifier.clone(), build_id.clone());
            continue;
        }
        total_bytes = total_bytes
            .checked_add(metadata.len())
            .context("bundled application snapshot byte count overflow")?;
        if total_bytes > MAX_GENERATION_BUNDLE_BYTES {
            bail!(
                "bundled application snapshot exceeds the {} byte aggregate limit",
                MAX_GENERATION_BUNDLE_BYTES
            );
        }
        // Use map index, not caller-controlled identifier, for the destination filename.
        let target = directory.join(format!("application-{index}"));
        copy_active_application(
            source,
            &target,
            BundledApplicationOrigin::IndependentSource,
            Some(deadline),
        )?;
        let build_id = build_id_probe(&target, identifier, session, Some(deadline))?;
        if build_id != expected_build_id {
            bail!(
                "replacement application {identifier:?} reports build {build_id:?}, not the requested build {expected_build_id:?}"
            );
        }
        prepared_sources.insert(identity, (target.clone(), build_id.clone()));
        prepared.insert(identifier.clone(), target);
        build_ids.insert(identifier.clone(), build_id);
    }
    deadline.check("finish bundled application snapshot")?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    directory_guard.committed = true;
    Ok(BundledApplicationSnapshot {
        directory,
        applications: prepared,
        build_ids,
    })
}

pub(super) fn cleanup_retired_application_directories(
    retired: &mut Vec<PathBuf>,
    current: &Path,
    leased: &BTreeSet<PathBuf>,
) {
    retired.retain(|directory| {
        if directory == current || leased.contains(directory) {
            return true;
        }
        let _ = fs::set_permissions(directory, fs::Permissions::from_mode(0o700));
        match fs::remove_dir_all(directory) {
            Ok(()) => {
                info!(
                    event = "retired_application_directory_removed",
                    path = %directory.display()
                );
                false
            }
            Err(error) => {
                warn!(
                    event = "retired_application_directory_cleanup_failed",
                    path = %directory.display(),
                    %error
                );
                true
            }
        }
    });
}

fn discard_unactivated_application_registry(registry: ApplicationRegistry) {
    let directory = registry.directory;
    let _ = fs::set_permissions(&directory, fs::Permissions::from_mode(0o700));
    if let Err(error) = fs::remove_dir_all(&directory) {
        warn!(
            event = "unactivated_application_directory_cleanup_failed",
            path = %directory.display(),
            %error
        );
    }
}

pub(super) struct UnactivatedApplicationRegistry {
    registry: Option<ApplicationRegistry>,
}

impl UnactivatedApplicationRegistry {
    pub(super) fn new(registry: ApplicationRegistry) -> Self {
        Self {
            registry: Some(registry),
        }
    }

    pub(super) fn commit(mut self) -> ApplicationRegistry {
        self.registry
            .take()
            .expect("unactivated application registry commits only once")
    }

    /// The registry being prepared, for the user application layer to be laid
    /// over before it commits.
    pub(super) fn get_mut(&mut self) -> &mut ApplicationRegistry {
        self.registry
            .as_mut()
            .expect("an unactivated application registry is held until it commits")
    }
}

impl Drop for UnactivatedApplicationRegistry {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.take() {
            discard_unactivated_application_registry(registry);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BundledApplicationOrigin {
    /// Source lifetime is independent of the active registry, so copy it to survive source removal.
    /// For direct app previews this is ordinary lifetime management, not a trust or acceptance
    /// boundary.
    IndependentSource,
    /// The source already has broker-managed lifetime. A hard link can give
    /// that inode the active registry's generation-unique lease without
    /// copying the bytes a second time.
    ReusableSnapshot,
}

pub(super) fn copy_active_application(
    source: &Path,
    target: &Path,
    origin: BundledApplicationOrigin,
    deadline: Option<&OperationDeadline>,
) -> Result<()> {
    copy_active_application_with_cloner(
        source,
        target,
        origin,
        deadline,
        clone_into_new_file_from_child,
        free_room_in,
    )
}

/// Marks, in an error's chain, a program copy into the active folder that
/// failed while the folder's filesystem had less free room than the program
/// needs. A start that fails with it says plainly that the disk is full.
#[derive(Debug)]
pub(super) struct NoRoomForActiveCopy {
    pub(super) needed_bytes: u64,
}

impl std::fmt::Display for NoRoomForActiveCopy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the disk has no room for a {} byte program copy",
            self.needed_bytes
        )
    }
}

impl std::error::Error for NoRoomForActiveCopy {}

/// The room an unprivileged writer may still use on `folder`'s filesystem.
fn free_room_in(folder: &Path) -> std::io::Result<u64> {
    let filesystem = rustix::fs::statvfs(folder)?;
    Ok(filesystem.f_bavail.saturating_mul(filesystem.f_frsize))
}

pub(super) fn copy_active_application_with_cloner(
    source: &Path,
    target: &Path,
    origin: BundledApplicationOrigin,
    deadline: Option<&OperationDeadline>,
    cloner: impl FnOnce(&File, &Path, Option<&OperationDeadline>) -> Result<u64>,
    free_room: impl FnOnce(&Path) -> std::io::Result<u64>,
) -> Result<()> {
    let source_metadata = fs::symlink_metadata(source).with_context(|| {
        format!(
            "inspect bundled application {} without following links",
            source.display()
        )
    })?;
    if !source_metadata.is_file() || source_metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
        bail!(
            "bundled application {} is not a regular file within the {} byte artifact limit",
            source.display(),
            MAX_GENERATION_ARTIFACT_BYTES
        );
    }
    if origin == BundledApplicationOrigin::ReusableSnapshot {
        // Must not fall back to copy: copying on unhealthy storage stalls the compositor loop.
        fs::hard_link(source, target).with_context(|| {
            format!(
                "link prepared bundled application {} into {}",
                source.display(),
                target.display()
            )
        })?;
        // The snapshot directory remains root-only, while this inode is also
        // reachable through the traversable active registry.
        fs::set_permissions(target, fs::Permissions::from_mode(0o755))?;
        if let Some(deadline) = deadline {
            deadline.check("finish active bundled application link")?;
        }
        return Ok(());
    }

    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(source)
        .with_context(|| {
            format!(
                "open bundled application {} without links",
                source.display()
            )
        })?;
    let metadata = input.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
        bail!(
            "bundled application {} is not a regular file within the {} byte artifact limit",
            source.display(),
            MAX_GENERATION_ARTIFACT_BYTES
        );
    }
    // Child-written + FICLONE avoids ETXTBSY from broker forks and mutable hard-links.
    // No fsync: live session state only; flushing can stall the 2s compositor watchdog.
    let needed_bytes = metadata.len();
    let (copied, method) = match cloner(&input, target, deadline) {
        Ok(copied) => (copied, "clone"),
        Err(_) => match copy_into_new_file_from_child(
            input,
            target,
            MAX_GENERATION_ARTIFACT_BYTES,
            deadline,
            &format!("copy active bundled application {}", target.display()),
        ) {
            Ok(copied) => (copied, "copy"),
            // The copying child reports a full disk only in its own words, so
            // the folder's free room decides whether this failure is one.
            Err(error) => {
                let folder = target.parent().unwrap_or(Path::new("."));
                return Err(match free_room(folder) {
                    Ok(free) if free < needed_bytes => {
                        error.context(NoRoomForActiveCopy { needed_bytes })
                    }
                    _ => error,
                });
            }
        },
    };
    if copied > MAX_GENERATION_ARTIFACT_BYTES {
        bail!(
            "bundled application {} grew beyond the {} byte artifact limit",
            source.display(),
            MAX_GENERATION_ARTIFACT_BYTES
        );
    }
    fs::set_permissions(target, fs::Permissions::from_mode(0o755))?;
    info!(event = "application_registry_materialized", method);
    if let Some(deadline) = deadline {
        deadline.check("finish active bundled application copy")?;
    }
    Ok(())
}

pub(super) fn read_repository_catalog(
    source_directory: &Path,
    bundled_origin: BundledApplicationOrigin,
    active_directory: &Path,
    session: &ApplicationSession,
    deadline: Option<&OperationDeadline>,
) -> Result<RepositoryCatalog> {
    // Candidate bundles are non-traversable to the desktop user and candidate code must not run as
    // root.
    // Expose the catalog helper via a short-lived active inode and remove it after both bounded
    // protocol calls finish.
    let probe_directory = active_directory.join(format!("catalog-probe-{}", Uuid::new_v4()));
    fs::create_dir(&probe_directory).with_context(|| {
        format!(
            "create repository app catalog probe directory {}",
            probe_directory.display()
        )
    })?;
    let _probe_guard = UncommittedApplicationDirectory {
        path: probe_directory.clone(),
        committed: false,
    };
    fs::set_permissions(&probe_directory, fs::Permissions::from_mode(0o711))?;
    let path = probe_directory.join(REPOSITORY_CATALOG_ARTIFACT);
    copy_active_application(
        &source_directory.join(REPOSITORY_CATALOG_ARTIFACT),
        &path,
        bundled_origin,
        deadline,
    )
    .context("prepare repository app catalog probe")?;
    let operation = "read repository app catalog";
    let output = bounded_application_probe_output(
        session_command(&path, session, None, None).arg("--seeddesk-app-catalog"),
        deadline,
        MAX_PROTOCOL_MESSAGE_BYTES,
        operation,
    )?;
    if !output.status.success() {
        bail!(
            "repository app catalog command exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let catalog: RepositoryCatalog =
        serde_json::from_slice(&output.stdout).context("decode repository app catalog")?;
    validate_repository_catalog(&catalog)?;
    // The catalog program is a generation bundle's own helper, which was
    // just run to answer its catalog; nothing runs it again to ask its build.
    // A slot it reserves must name the build its catalog names.
    if let Some(executable_id) = stamped_executable_build_id(&path, REPOSITORY_CATALOG_ARTIFACT)? {
        if executable_id != catalog.build_id {
            bail!(
                "repository catalog data build {:?} does not match its executable build {:?}",
                catalog.build_id,
                executable_id
            );
        }
    }
    Ok(catalog)
}

/// Reads a bounded repository catalog directly from an app-only gate checkout at activation time
/// (since app-only previews produce no generation artifact).
/// Retains the decoded catalog in the active registry transaction.
pub(super) fn read_repository_catalog_document(path: &Path) -> Result<RepositoryCatalog> {
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| {
            format!(
                "open app-only repository catalog {} without links",
                path.display()
            )
        })?;
    let metadata = input.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_PROTOCOL_MESSAGE_BYTES as u64 {
        bail!(
            "app-only repository catalog {} is not a regular file within the {} byte protocol limit",
            path.display(),
            MAX_PROTOCOL_MESSAGE_BYTES
        );
    }
    let mut encoded = Vec::new();
    Read::by_ref(&mut input)
        .take((MAX_PROTOCOL_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut encoded)
        .with_context(|| format!("read app-only repository catalog {}", path.display()))?;
    if encoded.len() > MAX_PROTOCOL_MESSAGE_BYTES {
        bail!(
            "app-only repository catalog {} exceeds the {} byte protocol limit",
            path.display(),
            MAX_PROTOCOL_MESSAGE_BYTES
        );
    }
    let catalog: RepositoryCatalog =
        serde_json::from_slice(&encoded).context("decode app-only repository catalog")?;
    validate_repository_catalog(&catalog)?;
    Ok(catalog)
}

/// Overlays only the changed/added app IDs named by an app-only preview onto the active catalog.
/// Unrelated entries in the worktree catalog are ignored because the canonical checkout and running
/// session may be at different revisions.
pub(super) fn merge_repository_catalog_changes(
    current: &RepositoryCatalog,
    worktree: &RepositoryCatalog,
    replacements: &BTreeMap<String, PathBuf>,
    removed: &BTreeSet<String>,
) -> Result<RepositoryCatalog> {
    let worktree_applications = worktree
        .applications
        .iter()
        .map(|application| (application.id.as_str(), application))
        .collect::<BTreeMap<_, _>>();
    let replacement_ids = replacements
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let worktree_ids = worktree_applications
        .keys()
        .copied()
        .collect::<BTreeSet<_>>();
    if worktree_ids != replacement_ids {
        bail!(
            "app-only catalog contains IDs {worktree_ids:?}, but replacement payloads name {replacement_ids:?}"
        );
    }
    let mut applications = current
        .applications
        .iter()
        .cloned()
        .map(|application| (application.id.clone(), application))
        .collect::<BTreeMap<_, _>>();

    for identifier in removed {
        if replacements.contains_key(identifier) {
            bail!("repository app {identifier:?} is both replaced and removed");
        }
        if worktree_applications.contains_key(identifier.as_str()) {
            bail!("removed repository app {identifier:?} is still present in the worktree catalog");
        }
        applications.remove(identifier);
    }
    for identifier in replacements.keys() {
        let application = worktree_applications
            .get(identifier.as_str())
            .with_context(|| {
                format!("changed repository app {identifier:?} is absent from the worktree catalog")
            })?;
        applications.insert(identifier.clone(), (*application).clone());
    }

    let mut applications = applications.into_values().collect::<Vec<_>>();
    applications.sort_by_cached_key(|application| {
        (application.title.to_lowercase(), application.id.clone())
    });
    let merged = RepositoryCatalog {
        schema: worktree.schema,
        build_id: worktree.build_id.clone(),
        applications,
    };
    validate_repository_catalog(&merged).context("validate direct application catalog update")?;
    Ok(merged)
}

fn manifest_with_repository_catalog(
    manifest: &GenerationManifest,
    catalog: &RepositoryCatalog,
) -> Result<GenerationManifest> {
    let mut combined = manifest.clone();
    combined.applications.extend(repository_application_specs(
        catalog,
        &manifest.repository_application_environment,
        manifest.repository_application_launcher.as_ref(),
    ));
    validate_application_registry(&combined.applications)?;
    crate::desktop_protocol::validate_service_relay_launchers(&combined)?;
    Ok(combined)
}

pub(super) fn prepare_application_registry(
    manifest: &GenerationManifest,
    repository_catalog: &RepositoryCatalog,
    source_directory: &Path,
    bundled_origin: BundledApplicationOrigin,
    active_directory: &Path,
    session: &ApplicationSession,
    deadline: Option<&OperationDeadline>,
) -> Result<ApplicationRegistry> {
    prepare_application_registry_with_probe(
        ApplicationRegistryPreparation {
            manifest,
            repository_catalog,
            source_directory,
            bundled_origin,
            active_directory,
            session,
            deadline,
            bundled_build_ids: None,
        },
        executable_build_id,
    )
}

pub(super) fn prepare_snapshotted_application_registry(
    manifest: &GenerationManifest,
    repository_catalog: &RepositoryCatalog,
    snapshot: &CandidateSnapshot,
    active_directory: &Path,
    session: &ApplicationSession,
    deadline: Option<&OperationDeadline>,
) -> Result<ApplicationRegistry> {
    prepare_application_registry_with_probe(
        ApplicationRegistryPreparation {
            manifest,
            repository_catalog,
            source_directory: &snapshot.applications,
            bundled_origin: BundledApplicationOrigin::ReusableSnapshot,
            active_directory,
            session,
            deadline,
            bundled_build_ids: Some(&snapshot.application_build_ids),
        },
        executable_build_id,
    )
}

pub(super) struct ApplicationRegistryPreparation<'a> {
    pub(super) manifest: &'a GenerationManifest,
    pub(super) repository_catalog: &'a RepositoryCatalog,
    pub(super) source_directory: &'a Path,
    pub(super) bundled_origin: BundledApplicationOrigin,
    pub(super) active_directory: &'a Path,
    pub(super) session: &'a ApplicationSession,
    pub(super) deadline: Option<&'a OperationDeadline>,
    /// Build identities read from these exact root-owned source inodes before
    /// the compositor entered its watchdog-bounded commit transaction.
    pub(super) bundled_build_ids: Option<&'a BTreeMap<String, String>>,
}

pub(super) fn prepare_application_registry_with_probe(
    preparation: ApplicationRegistryPreparation<'_>,
    build_id_probe: ApplicationBuildIdProbe,
) -> Result<ApplicationRegistry> {
    let ApplicationRegistryPreparation {
        manifest,
        repository_catalog,
        source_directory,
        bundled_origin,
        active_directory,
        session,
        deadline,
        bundled_build_ids,
    } = preparation;
    if bundled_build_ids.is_some() && bundled_origin != BundledApplicationOrigin::ReusableSnapshot {
        bail!("preverified application identities require a broker-owned reusable snapshot");
    }
    let manifest = manifest_with_repository_catalog(manifest, repository_catalog)?;
    validate_build_identity(&manifest.build_id)?;
    let mut expected_artifacts = manifest
        .applications
        .iter()
        .filter_map(|application| match &application.source {
            ApplicationSource::Bundled { artifact } => Some(artifact.clone()),
            ApplicationSource::System { .. } => None,
        })
        .collect::<BTreeSet<_>>();
    expected_artifacts.insert(REPOSITORY_CATALOG_ARTIFACT.to_owned());
    let actual_artifacts = fs::read_dir(source_directory)
        .with_context(|| {
            format!(
                "read generation application bundle {}",
                source_directory.display()
            )
        })?
        .map(|entry| {
            let entry = entry.context("read generation application bundle entry")?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow!("generation application artifact name is not UTF-8"))?;
            let metadata = entry
                .metadata()
                .with_context(|| format!("stat generation application artifact {name:?}"))?;
            if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                bail!("generation application artifact {name:?} is not an executable file");
            }
            Ok(name)
        })
        .collect::<Result<BTreeSet<_>>>()?;
    if actual_artifacts != expected_artifacts {
        bail!(
            "generation application bundle contains {:?}, but its manifest requires {:?}",
            actual_artifacts,
            expected_artifacts
        );
    }
    if let Some(build_ids) = bundled_build_ids {
        let mut verified_artifacts = build_ids.keys().cloned().collect::<BTreeSet<_>>();
        // A catalog program that reserves no slot has no identity to verify
        // (`probe_generation_snapshot_application_build_ids`).
        verified_artifacts.insert(REPOSITORY_CATALOG_ARTIFACT.to_owned());
        if verified_artifacts != actual_artifacts {
            bail!(
                "generation snapshot verified identities for {verified_artifacts:?}, but contains {actual_artifacts:?}"
            );
        }
    }

    let generation_directory = active_directory.join(format!(
        "generation-{}-{}",
        manifest.build_id,
        Uuid::new_v4()
    ));
    fs::create_dir(&generation_directory).with_context(|| {
        format!(
            "create active generation application directory {}",
            generation_directory.display()
        )
    })?;
    let mut directory_guard = UncommittedApplicationDirectory {
        path: generation_directory.clone(),
        committed: false,
    };
    fs::set_permissions(&generation_directory, fs::Permissions::from_mode(0o711))?;

    let mut applications = BTreeMap::new();
    // Several app recipes may share one artifact binary; prepare and probe each artifact once.
    // Shared recipes reuse the same immutable registry lease instead of recreating destinations or
    // duplicating user-staged storage.
    let mut bundled_executables = BTreeMap::<String, (PathBuf, String)>::new();
    let repository_apps = repository_catalog
        .applications
        .iter()
        .map(|application| (application.id.as_str(), application))
        .collect::<BTreeMap<_, _>>();
    for spec in &manifest.applications {
        if let Some(deadline) = deadline {
            deadline.check("prepare candidate application registry")?;
        }
        let (executable, build_id) = match &spec.source {
            ApplicationSource::Bundled { artifact } => {
                // Initial activation copies user-staged bytes and probes the exact launch path.
                // Reload preparation hard-links an already-probed immutable root-owned snapshot
                // inode without re-executing the probe.
                let (active, actual_build_id) = if let Some((active, actual_build_id)) =
                    bundled_executables.get(artifact)
                {
                    (active.clone(), actual_build_id.clone())
                } else {
                    let source = source_directory.join(artifact);
                    let active = generation_directory.join(artifact);
                    {
                        let _copy = performance::span(Phase::ApplicationRegistryCopy);
                        copy_active_application(&source, &active, bundled_origin, deadline)?;
                    }
                    let actual_build_id = {
                        let _identity = performance::span(Phase::ApplicationRegistryIdentity);
                        if let Some(build_ids) = bundled_build_ids {
                            verify_application_executable(&active, artifact)?;
                            build_ids.get(artifact).cloned().with_context(|| {
                                format!(
                                    "generation snapshot has no verified build identity for {artifact:?}"
                                )
                            })?
                        } else {
                            build_id_probe(&active, artifact, session, deadline)?
                        }
                    };
                    bundled_executables
                        .insert(artifact.clone(), (active.clone(), actual_build_id.clone()));
                    (active, actual_build_id)
                };
                if !repository_apps.contains_key(spec.id.as_str())
                    && actual_build_id != manifest.build_id
                {
                    bail!(
                        "generation build {:?} does not match bundled application {artifact:?} build {:?}",
                        manifest.build_id,
                        actual_build_id
                    );
                }
                (active, Some(actual_build_id))
            }
            ApplicationSource::System { executable } => {
                let path = PathBuf::from(executable);
                verify_stable_system_executable(&path, &spec.id)?;
                (path, None)
            }
        };
        let app_sandbox = repository_apps.get(spec.id.as_str()).and_then(|app| {
            app.repository.as_ref().map(|repository_name| {
                application_sandbox::ApplicationSandboxMetadata {
                    repository_name: repository_name.clone(),
                    application_id: app.id.clone(),
                    trust: RepositoryTrust::CoDev,
                    capabilities: app.capabilities.clone(),
                }
            })
        });
        applications.insert(
            spec.id.clone(),
            ActiveApplication {
                launcher_executable: None,
                launcher_registry_directory: None,
                cooperation_host_launcher: None,
                spec: spec.clone(),
                executable,
                registry_directory: matches!(&spec.source, ApplicationSource::Bundled { .. })
                    .then(|| generation_directory.clone()),
                build_id,
                app_sandbox,
            },
        );
    }
    if let Some(deadline) = deadline {
        deadline.check("finish candidate application registry")?;
    }
    bind_application_launchers(&mut applications)?;
    directory_guard.committed = true;
    for application in applications.values() {
        if application.registry_directory.is_some() {
            crate::session_provenance::observe_executable(&application.executable);
        }
    }
    Ok(ApplicationRegistry {
        applications,
        directory: generation_directory,
        user_layer: RegistryUserLayer::default(),
    })
}

pub(super) fn probe_generation_snapshot_application_build_ids(
    snapshot: &CandidateSnapshot,
    active_directory: &Path,
    session: &ApplicationSession,
    deadline: &OperationDeadline,
) -> Result<BTreeMap<String, String>> {
    probe_generation_snapshot_application_build_ids_with_probe(
        snapshot,
        active_directory,
        session,
        deadline,
        executable_build_id,
    )
}

pub(super) fn probe_generation_snapshot_application_build_ids_with_probe(
    snapshot: &CandidateSnapshot,
    active_directory: &Path,
    session: &ApplicationSession,
    deadline: &OperationDeadline,
    build_id_probe: ApplicationBuildIdProbe,
) -> Result<BTreeMap<String, String>> {
    deadline.check("begin generation application identity preparation")?;
    let applications_directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&snapshot.applications)
        .with_context(|| {
            format!(
                "open generation application snapshot {} without following links",
                snapshot.applications.display()
            )
        })?;
    let artifacts = directory_entry_names_bounded(&applications_directory, MAX_APPLICATIONS)?;
    let probe_directory = active_directory.join(format!("generation-probe-{}", Uuid::new_v4()));
    fs::create_dir(&probe_directory).with_context(|| {
        format!(
            "create generation application probe directory {}",
            probe_directory.display()
        )
    })?;
    let _probe_guard = UncommittedApplicationDirectory {
        path: probe_directory.clone(),
        committed: false,
    };
    // Snapshot directories are deliberately not traversable by the desktop
    // account. Give each exact snapshot inode one short-lived, unlisted path
    // through which its identity command can drop to that account.
    fs::set_permissions(&probe_directory, fs::Permissions::from_mode(0o711))?;

    let mut probes = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        deadline.check("prepare generation application identity probe")?;
        if !valid_application_artifact_name(&artifact) {
            bail!("generation candidate artifact name {artifact:?} is unsafe");
        }
        let source = snapshot.applications.join(&artifact);
        let executable = probe_directory.join(&artifact);
        copy_active_application(
            &source,
            &executable,
            BundledApplicationOrigin::ReusableSnapshot,
            Some(deadline),
        )?;
        probes.push((artifact, executable));
    }
    // Link all artifacts before spawning probes so none sees a file open for writing.
    // ordered_parallel runs ~40 probes concurrently while reporting the same deterministic first
    // failure as sequential order.
    let answers = crate::ordered_parallel::try_map_in_order(
        &probes,
        GENERATION_ARTIFACT_WORKERS,
        |(artifact, executable)| {
            // The catalog helper is not an application and is not executed to query its build.
            // Read only its stamped ELF slot here and refuse it if unstamped.
            if artifact == REPOSITORY_CATALOG_ARTIFACT {
                return stamped_executable_build_id(executable, artifact);
            }
            // Reject unstamped artifacts reporting UNIDENTIFIED_BUILD_ID.
            // Matching each concrete build id to its application recipes happens next in the
            // registry.
            let build_id = build_id_probe(executable, artifact, session, Some(deadline))?;
            if build_id == UNIDENTIFIED_BUILD_ID {
                bail!(
                    "generation candidate artifact {artifact:?} answers as an unidentified build: it was built without its identity stamped into it"
                );
            }
            Ok(Some(build_id))
        },
    )?;
    let build_ids = probes
        .into_iter()
        .map(|(artifact, _)| artifact)
        .zip(answers)
        .filter_map(|(artifact, build_id)| Some((artifact, build_id?)))
        .collect::<BTreeMap<_, _>>();
    deadline.check("finish generation application identity preparation")?;
    Ok(build_ids)
}

/// Builds a complete candidate registry combining unchanged active entries with changed/added apps
/// from the Try snapshot (omitting removed ones).
/// Lets the caller swap pointers atomically while running processes keep leases on the old registry
/// directory.
pub(super) fn prepare_application_registry_update(
    update: ApplicationRegistryUpdate<'_>,
) -> Result<ApplicationRegistry> {
    prepare_application_registry_update_with_probe(update, executable_build_id)
}

pub(super) type ApplicationBuildIdProbe =
    fn(&Path, &str, &ApplicationSession, Option<&OperationDeadline>) -> Result<String>;

/// Tracks bundled executables for one candidate registry when multiple recipes share an artifact.
/// Enforces three invariants: prepare once, reject differing source inodes, and probe the launch
/// path at most once.
struct CandidateBundledArtifacts<'a> {
    directory: PathBuf,
    session: &'a ApplicationSession,
    deadline: Option<&'a OperationDeadline>,
    probe: ApplicationBuildIdProbe,
    prepared: BTreeMap<String, PreparedBundledArtifact>,
}

struct PreparedBundledArtifact {
    active: PathBuf,
    source: (u64, u64),
    build_id: Option<String>,
}

impl<'a> CandidateBundledArtifacts<'a> {
    fn new(
        directory: PathBuf,
        session: &'a ApplicationSession,
        deadline: Option<&'a OperationDeadline>,
        probe: ApplicationBuildIdProbe,
    ) -> Self {
        Self {
            directory,
            session,
            deadline,
            probe,
            prepared: BTreeMap::new(),
        }
    }

    /// Installs artifact once in the candidate directory and returns its launch path.
    /// Subsequent entries sharing that artifact reuse the first inode so they cannot diverge or
    /// duplicate user-staged files.
    fn lease(
        &mut self,
        artifact: &str,
        source: &Path,
        origin: BundledApplicationOrigin,
    ) -> Result<PathBuf> {
        let metadata = fs::symlink_metadata(source).with_context(|| {
            format!(
                "inspect bundled application {} without following links",
                source.display()
            )
        })?;
        if !metadata.is_file() || metadata.len() > MAX_GENERATION_ARTIFACT_BYTES {
            bail!(
                "bundled application {} is not a regular file within the {} byte artifact limit",
                source.display(),
                MAX_GENERATION_ARTIFACT_BYTES
            );
        }
        let identity = (metadata.dev(), metadata.ino());
        if let Some(prepared) = self.prepared.get(artifact) {
            if prepared.source != identity {
                bail!(
                    "bundled artifact {artifact:?} resolves to different executables across its application entries"
                );
            }
            return Ok(prepared.active.clone());
        }
        let active = self.directory.join(artifact);
        copy_active_application(source, &active, origin, self.deadline)?;
        self.prepared.insert(
            artifact.to_owned(),
            PreparedBundledArtifact {
                active: active.clone(),
                source: identity,
                build_id: None,
            },
        );
        Ok(active)
    }

    fn build_id(&mut self, artifact: &str) -> Result<String> {
        let prepared = self.prepared.get_mut(artifact).with_context(|| {
            format!("bundled artifact {artifact:?} was not prepared before its build identity")
        })?;
        if let Some(build_id) = &prepared.build_id {
            return Ok(build_id.clone());
        }
        let build_id = (self.probe)(&prepared.active, artifact, self.session, self.deadline)?;
        prepared.build_id = Some(build_id.clone());
        Ok(build_id)
    }
}

pub(super) struct ApplicationRegistryUpdate<'a> {
    pub(super) manifest: &'a GenerationManifest,
    pub(super) repository_catalog: &'a RepositoryCatalog,
    pub(super) replacements: &'a BTreeMap<String, PathBuf>,
    pub(super) replacement_build_ids: Option<&'a BTreeMap<String, String>>,
    /// The build each replacement must answer, when the replacements come
    /// from several builds; without it, every one answers the catalog's.
    pub(super) replacement_expected_build_ids: Option<&'a BTreeMap<String, String>>,
    pub(super) replacement_origin: BundledApplicationOrigin,
    pub(super) current: &'a ApplicationRegistry,
    pub(super) active_directory: &'a Path,
    pub(super) session: &'a ApplicationSession,
    pub(super) deadline: Option<&'a OperationDeadline>,
}

pub(super) fn prepare_application_registry_update_with_probe(
    update: ApplicationRegistryUpdate<'_>,
    build_id_probe: ApplicationBuildIdProbe,
) -> Result<ApplicationRegistry> {
    let ApplicationRegistryUpdate {
        manifest,
        repository_catalog,
        replacements,
        replacement_build_ids,
        replacement_expected_build_ids,
        replacement_origin,
        current,
        active_directory,
        session,
        deadline,
    } = update;
    let manifest = manifest_with_repository_catalog(manifest, repository_catalog)?;
    validate_build_identity(&manifest.build_id)?;
    let repository_apps = repository_catalog
        .applications
        .iter()
        .map(|application| (application.id.as_str(), application))
        .collect::<BTreeMap<_, _>>();
    for identifier in replacements.keys() {
        if !repository_apps.contains_key(identifier.as_str()) {
            bail!(
                "direct application replacement {identifier:?} is absent from the new repository catalog"
            );
        }
    }
    if replacement_build_ids.is_some_and(|build_ids| {
        build_ids.len() != replacements.len()
            || build_ids
                .keys()
                .any(|identifier| !replacements.contains_key(identifier))
    }) {
        bail!("prepared direct application build identities do not match the replacement set");
    }

    let generation_directory = active_directory.join(format!(
        "generation-{}-{}",
        repository_catalog.build_id,
        Uuid::new_v4()
    ));
    fs::create_dir(&generation_directory).with_context(|| {
        format!(
            "create direct application registry directory {}",
            generation_directory.display()
        )
    })?;
    let mut directory_guard = UncommittedApplicationDirectory {
        path: generation_directory.clone(),
        committed: false,
    };
    fs::set_permissions(&generation_directory, fs::Permissions::from_mode(0o711))?;

    let mut consumed_replacements = BTreeSet::new();
    let mut applications = BTreeMap::new();
    let mut artifacts = CandidateBundledArtifacts::new(
        generation_directory.clone(),
        session,
        deadline,
        build_id_probe,
    );
    for spec in &manifest.applications {
        if let Some(deadline) = deadline {
            deadline.check("prepare direct application registry")?;
        }
        let (executable, registry_directory, build_id) = match &spec.source {
            ApplicationSource::System { executable } => {
                let path = PathBuf::from(executable);
                verify_stable_system_executable(&path, &spec.id)?;
                (path, None, None)
            }
            ApplicationSource::Bundled { artifact } => {
                let (source, origin, expected_build_id, retained_build_id, consumes_replacement) =
                    if repository_apps.contains_key(spec.id.as_str()) {
                        if let Some(source) = replacements.get(&spec.id) {
                            let expected = match replacement_expected_build_ids {
                                Some(build_ids) => build_ids
                                    .get(&spec.id)
                                    .with_context(|| {
                                        format!(
                                            "changed application {:?} names no build it must answer",
                                            spec.id
                                        )
                                    })?
                                    .as_str(),
                                None => repository_catalog.build_id.as_str(),
                            };
                            (
                                source.clone(),
                                replacement_origin,
                                Some(expected),
                                None,
                                true,
                            )
                        } else {
                            let previous =
                                current.generation_entry(&spec.id).with_context(|| {
                                    format!(
                                "new repository application {:?} has no replacement executable",
                                spec.id
                            )
                                })?;
                            if previous.spec != *spec {
                                bail!(
                                "repository application {:?} changed its launch specification without a replacement executable",
                                spec.id
                            );
                            }
                            (
                                previous.executable.clone(),
                                BundledApplicationOrigin::ReusableSnapshot,
                                None,
                                previous.build_id.clone(),
                                false,
                            )
                        }
                    } else {
                        let previous = current.generation_entry(&spec.id).with_context(|| {
                            format!(
                            "standing desktop application {:?} is missing from the active registry",
                            spec.id
                        )
                        })?;
                        if previous.spec != *spec {
                            bail!(
                            "standing desktop application {:?} no longer matches its active registry entry",
                            spec.id
                        );
                        }
                        (
                            previous.executable.clone(),
                            BundledApplicationOrigin::ReusableSnapshot,
                            None,
                            previous.build_id.clone(),
                            false,
                        )
                    };
                let active = artifacts.lease(artifact, &source, origin)?;
                let build_id = if let Some(expected) = expected_build_id {
                    let actual = match replacement_build_ids {
                        Some(build_ids) => build_ids
                            .get(&spec.id)
                            .with_context(|| {
                                format!(
                                    "changed application {:?} has no prepared build identity",
                                    spec.id
                                )
                            })?
                            .clone(),
                        None => artifacts.build_id(artifact)?,
                    };
                    if actual != expected {
                        bail!(
                            "repository catalog build {expected:?} does not match changed application {artifact:?} build {actual:?}"
                        );
                    }
                    actual
                } else {
                    retained_build_id.with_context(|| {
                        format!(
                            "standing bundled application {:?} has no exact build identity",
                            spec.id
                        )
                    })?
                };
                if consumes_replacement {
                    consumed_replacements.insert(spec.id.clone());
                }
                (active, Some(generation_directory.clone()), Some(build_id))
            }
        };
        let app_sandbox = repository_apps.get(spec.id.as_str()).and_then(|app| {
            app.repository.as_ref().map(|repository_name| {
                application_sandbox::ApplicationSandboxMetadata {
                    repository_name: repository_name.clone(),
                    application_id: app.id.clone(),
                    trust: RepositoryTrust::CoDev,
                    capabilities: app.capabilities.clone(),
                }
            })
        });
        applications.insert(
            spec.id.clone(),
            ActiveApplication {
                launcher_executable: None,
                launcher_registry_directory: None,
                cooperation_host_launcher: None,
                spec: spec.clone(),
                executable,
                registry_directory,
                build_id,
                app_sandbox,
            },
        );
    }
    if consumed_replacements.len() != replacements.len() {
        let unused = replacements
            .keys()
            .filter(|identifier| !consumed_replacements.contains(*identifier))
            .collect::<Vec<_>>();
        bail!("direct application replacements were not consumed: {unused:?}");
    }
    if let Some(deadline) = deadline {
        deadline.check("finish direct application registry")?;
    }
    bind_application_launchers(&mut applications)?;
    directory_guard.committed = true;
    for application in applications.values() {
        if application.registry_directory.is_some() {
            crate::session_provenance::observe_executable(&application.executable);
        }
    }
    Ok(ApplicationRegistry {
        applications,
        directory: generation_directory,
        user_layer: RegistryUserLayer::default(),
    })
}

/// Replaces only the executable bytes of named bundled apps while preserving all launch specs from
/// the active registry (rollback is automatic on error).
/// Shared artifacts are atomic: a request naming one sharing recipe must name all of them with one
/// common source file.
pub(super) fn prepare_bundled_executable_replacement(
    replacement: BundledExecutableReplacement<'_>,
) -> Result<ApplicationRegistry> {
    prepare_bundled_executable_replacement_with_probe(replacement, executable_build_id)
}

pub(super) struct BundledExecutableReplacement<'a> {
    /// Application identifier in the active registry to its replacement
    /// executable. Nonempty; every identifier must already be present and
    /// bundled.
    pub(super) replacements: &'a BTreeMap<String, PathBuf>,
    pub(super) replacement_build_ids: Option<&'a BTreeMap<String, String>>,
    pub(super) replacement_origin: BundledApplicationOrigin,
    /// The build identity every replacement executable must report from
    /// `--seeddesk-build-id` once it sits at the exact path that will launch.
    pub(super) expected_build_id: &'a str,
    pub(super) current: &'a ApplicationRegistry,
    pub(super) active_directory: &'a Path,
    pub(super) session: &'a ApplicationSession,
    pub(super) deadline: Option<&'a OperationDeadline>,
}

pub(super) fn prepare_bundled_executable_replacement_with_probe(
    replacement: BundledExecutableReplacement<'_>,
    build_id_probe: ApplicationBuildIdProbe,
) -> Result<ApplicationRegistry> {
    let BundledExecutableReplacement {
        replacements,
        replacement_build_ids,
        replacement_origin,
        expected_build_id,
        current,
        active_directory,
        session,
        deadline,
    } = replacement;
    validate_build_identity(expected_build_id)?;
    if replacements.is_empty() {
        bail!("bundled executable replacement names no applications");
    }
    if replacements.len() > MAX_APPLICATIONS {
        bail!("bundled executable replacement names more than {MAX_APPLICATIONS} applications");
    }
    if replacement_build_ids.is_some_and(|build_ids| {
        build_ids.len() != replacements.len()
            || build_ids
                .keys()
                .any(|identifier| !replacements.contains_key(identifier))
    }) {
        bail!("prepared bundled application build identities do not match the replacement set");
    }

    // Validate all identifiers before creating any directory.
    // Entries overlaid by the user layer are refused here (they update via the layer), while
    // generation entries hidden by the layer are included.
    let mut replaced_artifacts = BTreeSet::new();
    for (identifier, source) in replacements {
        if current.user_layer.laid.contains(identifier) {
            bail!(
                "application {identifier:?} comes from the user application layer, whose own change replaces it"
            );
        }
        let active = current.generation_entry(identifier).with_context(|| {
            format!("application {identifier:?} is not in the active application registry")
        })?;
        let ApplicationSource::Bundled { artifact } = &active.spec.source else {
            bail!(
                "application {identifier:?} runs a system executable the broker does not own, so its bytes cannot be replaced"
            );
        };
        if !source.is_absolute() {
            bail!("replacement executable for application {identifier:?} must be absolute");
        }
        replaced_artifacts.insert(artifact.clone());
    }
    for (identifier, active) in current.generation_entries() {
        let ApplicationSource::Bundled { artifact } = &active.spec.source else {
            continue;
        };
        if replaced_artifacts.contains(artifact) && !replacements.contains_key(identifier) {
            bail!(
                "bundled artifact {artifact:?} also backs application {identifier:?}, which this request does not replace"
            );
        }
    }

    carry_over_generation_entries(GenerationEntryCarryOver {
        current,
        replacements,
        replacement_build_ids,
        replacement_origin,
        expected_build_id: Some(expected_build_id),
        active_directory,
        session,
        deadline,
        build_id_probe,
    })
}

/// Copies only the generation's own entries (including those hidden by the user layer) via their
/// current inodes.
/// Allows a user-layer change to re-overlay on top without altering generation specs, executables,
/// or build ids.
pub(super) fn prepare_generation_registry_copy(
    current: &ApplicationRegistry,
    active_directory: &Path,
    session: &ApplicationSession,
    deadline: Option<&OperationDeadline>,
) -> Result<ApplicationRegistry> {
    carry_over_generation_entries(GenerationEntryCarryOver {
        current,
        replacements: &BTreeMap::new(),
        replacement_build_ids: None,
        replacement_origin: BundledApplicationOrigin::ReusableSnapshot,
        expected_build_id: None,
        active_directory,
        session,
        deadline,
        build_id_probe: executable_build_id,
    })
}

struct GenerationEntryCarryOver<'a> {
    current: &'a ApplicationRegistry,
    /// Generation entries whose executable comes from elsewhere, all of them
    /// already resolved against `current`.
    replacements: &'a BTreeMap<String, PathBuf>,
    replacement_build_ids: Option<&'a BTreeMap<String, String>>,
    replacement_origin: BundledApplicationOrigin,
    /// The build every replacement must report; required exactly when there
    /// are replacements.
    expected_build_id: Option<&'a str>,
    active_directory: &'a Path,
    session: &'a ApplicationSession,
    deadline: Option<&'a OperationDeadline>,
    build_id_probe: ApplicationBuildIdProbe,
}

/// Gives every generation entry of the active registry its place in a new
/// registry directory, replacing the executables of `replacements`, and
/// leasing every other bundled one through the inode it resolves to now.
fn carry_over_generation_entries(
    carry_over: GenerationEntryCarryOver<'_>,
) -> Result<ApplicationRegistry> {
    let GenerationEntryCarryOver {
        current,
        replacements,
        replacement_build_ids,
        replacement_origin,
        expected_build_id,
        active_directory,
        session,
        deadline,
        build_id_probe,
    } = carry_over;
    ensure!(
        replacements.is_empty() || expected_build_id.is_some(),
        "replacement executables need the build they must report"
    );
    let replaced_artifacts = replacements
        .keys()
        .filter_map(|identifier| current.generation_entry(identifier))
        .filter_map(|active| match &active.spec.source {
            ApplicationSource::Bundled { artifact } => Some(artifact.clone()),
            ApplicationSource::System { .. } => None,
        })
        .collect::<BTreeSet<_>>();
    let generation_directory = active_directory.join(format!(
        "generation-{}-{}",
        expected_build_id.unwrap_or("standing"),
        Uuid::new_v4()
    ));
    fs::create_dir(&generation_directory).with_context(|| {
        format!(
            "create replacement application registry directory {}",
            generation_directory.display()
        )
    })?;
    let mut directory_guard = UncommittedApplicationDirectory {
        path: generation_directory.clone(),
        committed: false,
    };
    fs::set_permissions(&generation_directory, fs::Permissions::from_mode(0o711))?;

    let mut artifacts = CandidateBundledArtifacts::new(
        generation_directory.clone(),
        session,
        deadline,
        build_id_probe,
    );
    let mut applications = BTreeMap::new();
    for (identifier, active) in current.generation_entries() {
        let identifier = identifier.to_owned();
        if let Some(deadline) = deadline {
            deadline.check("prepare replacement application registry")?;
        }
        let (executable, registry_directory, build_id) = match &active.spec.source {
            ApplicationSource::System { executable } => {
                let path = PathBuf::from(executable);
                verify_stable_system_executable(&path, &identifier)?;
                (path, None, None)
            }
            ApplicationSource::Bundled { artifact } => {
                // Replacements use replacement_origin (giving a new private inode from an
                // independent source).
                // Carried-over entries lease the active inode they already resolve to.
                let (source, origin) = match replacements.get(&identifier) {
                    Some(source) => (source.clone(), replacement_origin),
                    None => (
                        active.executable.clone(),
                        BundledApplicationOrigin::ReusableSnapshot,
                    ),
                };
                let prepared = artifacts.lease(artifact, &source, origin)?;
                let build_id = if replaced_artifacts.contains(artifact) {
                    let actual = match replacement_build_ids {
                        Some(build_ids) => build_ids
                            .get(&identifier)
                            .with_context(|| {
                                format!(
                                    "replacement application {identifier:?} has no prepared build identity"
                                )
                            })?
                            .clone(),
                        None => artifacts.build_id(artifact)?,
                    };
                    if Some(actual.as_str()) != expected_build_id {
                        bail!(
                            "replacement application {artifact:?} reports build {actual:?}, not the requested build {:?}",
                            expected_build_id.unwrap_or_default()
                        );
                    }
                    actual
                } else {
                    active.build_id.clone().with_context(|| {
                        format!(
                            "standing bundled application {identifier:?} has no exact build identity"
                        )
                    })?
                };
                (prepared, Some(generation_directory.clone()), Some(build_id))
            }
        };
        applications.insert(
            identifier.clone(),
            ActiveApplication {
                launcher_executable: None,
                launcher_registry_directory: None,
                cooperation_host_launcher: None,
                spec: active.spec.clone(),
                executable,
                registry_directory,
                build_id,
                app_sandbox: active.app_sandbox.clone(),
            },
        );
    }
    if let Some(deadline) = deadline {
        deadline.check("finish replacement application registry")?;
    }
    bind_application_launchers(&mut applications)?;
    directory_guard.committed = true;
    for application in applications.values() {
        if application.registry_directory.is_some() {
            crate::session_provenance::observe_executable(&application.executable);
        }
    }
    Ok(ApplicationRegistry {
        applications,
        directory: generation_directory,
        user_layer: RegistryUserLayer::default(),
    })
}

/// Rebind every prelude to this candidate registry's exact retained primary
/// image. Running launches retain the previous directory and its provenance.
pub(super) fn bind_application_launchers(
    applications: &mut BTreeMap<String, ActiveApplication>,
) -> Result<()> {
    let bundled = applications
        .values()
        .filter(|application| application.spec.launcher.is_none())
        .filter_map(|application| match &application.spec.source {
            ApplicationSource::Bundled { artifact } => Some((
                artifact.clone(),
                Arc::new(AcceptedApplicationLauncher {
                    spec: application.spec.clone(),
                    executable: application.executable.clone(),
                    registry_directory: application.registry_directory.clone(),
                    build_id: application.build_id.clone(),
                }),
            )),
            ApplicationSource::System { .. } => None,
        })
        .collect::<BTreeMap<_, _>>();
    for application in applications.values_mut() {
        let primary = application
            .spec
            .launcher
            .as_ref()
            .map(|launcher| match &launcher.source {
                ApplicationSource::Bundled { artifact } => bundled
                    .get(artifact)
                    .cloned()
                    .context("application launcher has no retained primary image"),
                ApplicationSource::System { .. } => bail!("application launcher is not bundled"),
            })
            .transpose()?;
        application.launcher_executable =
            primary.as_ref().map(|primary| primary.executable.clone());
        application.launcher_registry_directory = primary
            .as_ref()
            .and_then(|primary| primary.registry_directory.clone());
        application.cooperation_host_launcher =
            primary.or_else(|| match &application.spec.source {
                ApplicationSource::Bundled { artifact } => bundled.get(artifact).cloned(),
                ApplicationSource::System { .. } => None,
            });
    }
    Ok(())
}

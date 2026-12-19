use crate::contract::{ARTIFACT_PROBE_TIMEOUT, MAX_BUILD_ID_BYTES, MAX_PROBE_STDERR_BYTES};
use crate::generation::bundle::validate_generation_bundle_sizes;
use crate::preflight::host::BWRAP_PATH;
use crate::process::bounded_command_output;
use crate::session::identity::{current_session_identity, SessionIdentity};
use crate::trust::{verify_release_artifact, verify_stable_system_executable};
use anyhow::{bail, Context, Result};
use seeddesk::desktop_protocol::{
    repository_application_specs, validate_application_environment, validate_application_registry,
    validate_build_identity, validate_policy, validate_repository_catalog, ApplicationSource,
    GenerationManifest, RepositoryCatalog, MAX_PROTOCOL_MESSAGE_BYTES, REPOSITORY_CATALOG_ARTIFACT,
};
use seeddesk::generation_bundle::{GENERATION_ARTIFACT_WORKERS, RENDERER_BUNDLE_ENTRY};
use seeddesk::ordered_parallel::try_map_in_order;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

#[derive(Deserialize)]
struct RendererManifestProbe {
    bundle_entry: String,
    build_id: String,
    protocol_major: u16,
    #[allow(dead_code)]
    protocol_minor: u16,
    max_message_bytes: usize,
    max_message_fds: usize,
    scene_ring_bytes: usize,
}
pub(crate) struct ArtifactProbeSandbox {
    identity: SessionIdentity,
    hidden_paths: Vec<PathBuf>,
    visible_artifacts: Vec<PathBuf>,
}

/// Asks an executable one fixed question. `Sync` because a bundle's
/// artifacts are asked theirs several at a time.
pub(crate) trait ArtifactProbe: Sync {
    fn output(&self, path: &Path, argument: &str, label: &str, limit: usize) -> Result<String>;
}

impl ArtifactProbeSandbox {
    pub(crate) fn new(
        identity: SessionIdentity,
        hidden_paths: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mut hidden_paths = hidden_paths
            .into_iter()
            .filter(|path| path.is_absolute() && path != Path::new("/"))
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>();
        hidden_paths.sort_by_key(|path| path.components().count());
        let mut minimal = Vec::<PathBuf>::new();
        for path in hidden_paths {
            if !minimal.iter().any(|parent| path.starts_with(parent)) {
                minimal.push(path);
            }
        }
        Self {
            identity,
            hidden_paths: minimal,
            visible_artifacts: Vec::new(),
        }
    }

    /// Bubblewrap resolves bind sources in the original filesystem; mount checked bytes read-only
    /// into private scratch after all masks.
    /// Prevents the read-only root or masked scratch directory from hiding their destination.
    pub(crate) fn with_visible_artifacts(mut self, path: PathBuf) -> Self {
        self.visible_artifacts.push(path);
        self
    }

    pub(crate) fn command(&self, path: &Path, argument: &str) -> Command {
        let mut command = seeddesk::sandbox::namespace_command(BWRAP_PATH);
        command.env_clear().args([
            "--die-with-parent",
            "--new-session",
            "--unshare-pid",
            "--unshare-net",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/run",
            "--tmpfs",
            "/tmp",
        ]);
        for hidden in &self.hidden_paths {
            command.arg("--tmpfs").arg(hidden);
        }
        let mut executable = path.to_path_buf();
        for (index, source) in self.visible_artifacts.iter().enumerate() {
            let target = PathBuf::from(format!("/tmp/seeddesk-checked-artifacts-{index}"));
            command.arg("--ro-bind").arg(source).arg(&target);
            if let Ok(relative) = path.strip_prefix(source) {
                executable = target.join(relative);
            }
        }
        command
            .args([
                "--clearenv",
                "--setenv",
                "HOME",
                "/tmp/seeddesk-probe-home",
                "--setenv",
                "PATH",
                "/usr/bin:/bin",
                "--setenv",
                "LANG",
                "C.UTF-8",
                "--dir",
                "/tmp/seeddesk-probe-home",
                "--chdir",
                "/",
                "--",
            ])
            .arg(executable)
            .arg(argument);
        command
    }
}

impl ArtifactProbe for ArtifactProbeSandbox {
    fn output(&self, path: &Path, argument: &str, label: &str, limit: usize) -> Result<String> {
        let mut command = self.command(path, argument);
        let output = bounded_command_output(
            &mut command,
            &format!("probe {label} {}", path.display()),
            ARTIFACT_PROBE_TIMEOUT,
            limit,
            MAX_PROBE_STDERR_BYTES,
            Some(&self.identity),
        )?;
        String::from_utf8(output.stdout)
            .with_context(|| format!("{label} probe output is not UTF-8"))
    }
}

#[cfg(test)]
pub(crate) struct DirectArtifactProbe;

#[cfg(test)]
impl ArtifactProbe for DirectArtifactProbe {
    fn output(&self, path: &Path, argument: &str, label: &str, limit: usize) -> Result<String> {
        let mut command = Command::new(path);
        command
            .arg(argument)
            .env_clear()
            .env("PATH", "/usr/bin:/bin");
        let output = bounded_command_output(
            &mut command,
            &format!("test-probe {label} {}", path.display()),
            ARTIFACT_PROBE_TIMEOUT,
            limit,
            MAX_PROBE_STDERR_BYTES,
            None,
        )?;
        String::from_utf8(output.stdout)
            .with_context(|| format!("{label} probe output is not UTF-8"))
    }
}

pub(crate) fn current_account_identity() -> Result<SessionIdentity> {
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let account = seeddesk::authentication::identity::by_uid(uid)?;
    if account.gid != gid {
        bail!("effective GID does not match the NSS primary group for artifact-probe UID {uid}");
    }
    let home = account.home;
    if home == Path::new("/") {
        bail!("artifact-probe account HOME cannot be the filesystem root");
    }
    let mut identity = current_session_identity(&home)?;
    identity.user = account.user;
    Ok(identity)
}

pub(crate) fn current_artifact_probe_context() -> Result<(SessionIdentity, Vec<PathBuf>)> {
    // Ignore caller HOME/USER; synthetic HOME would expose the real account tree inside the
    // sandbox.
    let identity = current_account_identity()?;
    let mut hidden = vec![identity.home.clone()];
    if let Some(project) = env::var_os("SEEDDESK_PROJECT_ROOT").map(PathBuf::from) {
        if !project.is_absolute() || project == Path::new("/") {
            bail!("SEEDDESK_PROJECT_ROOT must be an absolute non-root path for artifact probes");
        }
        let metadata = fs::symlink_metadata(&project).with_context(|| {
            format!("inspect artifact-probe project root {}", project.display())
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!(
                "artifact-probe project root {} must be a real directory",
                project.display()
            );
        }
        if fs::canonicalize(&project)? != project {
            bail!(
                "artifact-probe project root {} must already be canonical",
                project.display()
            );
        }
        hidden.push(project);
    }
    Ok((identity, hidden))
}

/// Only mask <root>/target/release/<artifact>; /proc/<pid>/fd/<fd> masks break in bwrap's new PID
/// namespace.
pub(crate) fn inferred_artifact_project_root(desktop: &Path) -> Option<PathBuf> {
    let release = desktop.parent()?;
    if release.file_name()? != "release" {
        return None;
    }
    let target = release.parent()?;
    if target.file_name()? != "target" {
        return None;
    }
    let project = target.parent()?;
    (project.is_absolute() && project != Path::new("/")).then(|| project.to_path_buf())
}

pub(crate) fn current_artifact_probe(
    desktop: &Path,
    renderer: &Path,
) -> Result<ArtifactProbeSandbox> {
    let (identity, mut hidden) = current_artifact_probe_context()?;
    // release/target/project is the normal source layout. Hiding this inferred
    // root as well covers private Mutator worktrees even though the launched
    // Mutator's inherited project-root variable names the canonical checkout.
    for path in [desktop, renderer] {
        if let Some(project) = inferred_artifact_project_root(path) {
            hidden.push(project);
        }
    }
    expose_account_runtime(ArtifactProbeSandbox::new(identity, hidden))
}

pub(crate) fn current_sealed_artifact_probe() -> Result<ArtifactProbeSandbox> {
    let (identity, hidden) = current_artifact_probe_context()?;
    expose_account_runtime(ArtifactProbeSandbox::new(identity, hidden))
}

fn expose_account_runtime(mut probe: ArtifactProbeSandbox) -> Result<ArtifactProbeSandbox> {
    let layout = seeddesk::locations::RuntimeLocations::from_session_or_host()?;
    for location in [
        seeddesk::locations::ARTIFACT_DIRECTORY,
        seeddesk::locations::GENERATION_CATALOG_DIRECTORY,
    ] {
        probe = probe.with_visible_artifacts(layout.resolve(location));
    }
    Ok(probe)
}

pub(crate) fn generation_build_id(
    probe: &impl ArtifactProbe,
    path: &Path,
    label: &str,
) -> Result<String> {
    let output = probe.output(path, "--seeddesk-build-id", label, MAX_BUILD_ID_BYTES)?;
    let build_id = output.trim();
    if validate_build_identity(build_id).is_err() {
        bail!("{label} returned an invalid build identity {build_id:?}");
    }
    Ok(build_id.to_owned())
}

pub(crate) fn verify_generation_bundle_paths_with_probe(
    desktop: &Path,
    renderer: &Path,
    applications: &BTreeMap<String, PathBuf>,
    expected_build_id: Option<&str>,
    probe: &impl ArtifactProbe,
) -> Result<()> {
    validate_generation_bundle_sizes(desktop, renderer, applications)?;
    verify_release_artifact(desktop, "desktop generation")?;
    let desktop_id = generation_build_id(probe, desktop, "desktop generation")?;
    let manifest_output = probe.output(
        desktop,
        "--seeddesk-manifest",
        "desktop generation manifest",
        MAX_PROTOCOL_MESSAGE_BYTES,
    )?;
    let manifest: GenerationManifest = serde_json::from_str(&manifest_output)
        .context("decode exact desktop generation manifest")?;
    seeddesk::desktop_protocol::validate_generation_recovery(&manifest.recovery_arguments)?;
    seeddesk::desktop_protocol::validate_service_relay_launchers(&manifest)?;
    // Publication validates only the bundle, not compatibility with this controller (activation
    // enforces that via the broker handshake).
    // Only manifest decoding assumes a known shape; the merge manager routes token mismatches to
    // the replacing launch.
    if manifest.build_id != desktop_id {
        bail!(
            "desktop manifest build {:?} does not match the executable build {desktop_id:?}",
            manifest.build_id
        );
    }
    validate_policy(&manifest.policy).context("validate staged desktop policy")?;
    validate_application_registry(&manifest.applications)
        .context("validate staged desktop application registry")?;

    verify_release_artifact(renderer, "render daemon")?;
    let renderer_id = generation_build_id(probe, renderer, "render daemon")?;
    if renderer_id != desktop_id {
        bail!(
            "desktop generation build {desktop_id:?} does not match render daemon build {renderer_id:?}; rebuild the complete workspace before staging"
        );
    }
    let renderer_manifest_output = probe.output(
        renderer,
        "--seeddesk-manifest",
        "render daemon manifest",
        MAX_PROTOCOL_MESSAGE_BYTES,
    )?;
    let renderer_manifest: RendererManifestProbe = serde_json::from_str(&renderer_manifest_output)
        .context("decode exact render daemon manifest")?;
    if renderer_manifest.bundle_entry != RENDERER_BUNDLE_ENTRY {
        bail!(
            "render daemon manifest bundle entry {:?} does not match expected {:?}",
            renderer_manifest.bundle_entry,
            RENDERER_BUNDLE_ENTRY
        );
    }
    if renderer_manifest.build_id != renderer_id {
        bail!(
            "render daemon manifest build {:?} does not match the executable build {renderer_id:?}",
            renderer_manifest.build_id
        );
    }
    if renderer_manifest.protocol_major == 0
        || renderer_manifest.max_message_bytes == 0
        || renderer_manifest.max_message_fds == 0
        || renderer_manifest.scene_ring_bytes == 0
    {
        bail!("render daemon manifest declares an invalid wire protocol capability");
    }

    let catalog_path = applications
        .get(REPOSITORY_CATALOG_ARTIFACT)
        .context("generation bundle omits its repository app catalog")?;
    verify_release_artifact(catalog_path, "repository app catalog")?;
    let catalog_build_id = generation_build_id(probe, catalog_path, "repository app catalog")?;
    if let Some(expected) = expected_build_id {
        if catalog_build_id != expected {
            bail!(
                "repository app catalog build {catalog_build_id:?} does not match expected exact build {expected:?}"
            );
        }
    }
    let catalog_output = probe.output(
        catalog_path,
        "--seeddesk-app-catalog",
        "repository app catalog",
        MAX_PROTOCOL_MESSAGE_BYTES,
    )?;
    let catalog: RepositoryCatalog =
        serde_json::from_str(&catalog_output).context("decode repository app catalog")?;
    validate_repository_catalog(&catalog).context("validate repository app catalog")?;
    if catalog.build_id != catalog_build_id {
        bail!(
            "repository app catalog data build {:?} does not match executable build {catalog_build_id:?}",
            catalog.build_id
        );
    }

    validate_application_environment(&manifest.repository_application_environment)
        .context("validate repository application environment")?;
    let repository_specs = repository_application_specs(
        &catalog,
        &manifest.repository_application_environment,
        manifest.repository_application_launcher.as_ref(),
    );
    let mut combined_specs = manifest.applications.clone();
    combined_specs.extend(repository_specs);
    validate_application_registry(&combined_specs)
        .context("validate combined generation application registry")?;

    let mut expected = BTreeSet::from([REPOSITORY_CATALOG_ARTIFACT.to_owned()]);
    let mut core_artifacts = BTreeSet::new();
    for application in &manifest.applications {
        match &application.source {
            ApplicationSource::Bundled { artifact } => {
                expected.insert(artifact.clone());
                core_artifacts.insert(artifact.clone());
            }
            ApplicationSource::System { executable } => {
                verify_stable_system_executable(
                    Path::new(executable),
                    &format!("system application {:?}", application.id),
                )
                .with_context(|| {
                    format!(
                        "install the one exact executable declared for application {:?}",
                        application.id
                    )
                })?;
            }
        }
    }
    expected.extend(
        catalog
            .applications
            .iter()
            .map(|application| application.artifact.clone()),
    );
    let actual = applications.keys().cloned().collect::<BTreeSet<_>>();
    if actual != expected {
        bail!(
            "desktop and repository catalogs require bundled artifacts {:?}, but the build supplied {:?}",
            expected,
            actual
        );
    }
    // Each bundled application answers on its own, so the probes overlap; a
    // refusal still names the artifact a walk in name order would have.
    let bundled = applications
        .iter()
        .filter(|(artifact, _)| artifact.as_str() != REPOSITORY_CATALOG_ARTIFACT)
        .collect::<Vec<_>>();
    try_map_in_order(&bundled, GENERATION_ARTIFACT_WORKERS, |(artifact, path)| {
        verify_release_artifact(path, &format!("bundled application {artifact:?}"))?;
        let application_id =
            generation_build_id(probe, path, &format!("bundled application {artifact:?}"))?;
        if core_artifacts.contains(*artifact) && application_id != desktop_id {
            bail!(
                "desktop generation build {desktop_id:?} does not match bundled application {artifact:?} build {application_id:?}; rebuild the complete workspace before staging"
            );
        }
        Ok(())
    })?;
    Ok(())
}

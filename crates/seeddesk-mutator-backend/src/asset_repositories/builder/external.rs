//! Hermetic two-phase offline build and test pipeline for `External` asset
//! repositories.
//!
//! Unlike co-developed (`CoDev`) repositories, which participate in SeedDesk's
//! `SDScheduler` job graph and shared proof/component/compiler caches, an
//! `External` repository is treated as untrusted third-party Rust source code:
//!
//! - **Phase 0 (Host Static Pre-Validation, zero foreign code executed):**
//!   Validates the clean clone `HEAD`, refuses `dependency_policy = false` in
//!   `seeddesk-app-repository.toml`, walks the clone without following symlinks
//!   to refuse any `.cargo` symlink/special file and collect every `.cargo`
//!   directory/file mask, discovers top-level apps, and validates their
//!   manifests, Cargo metadata, lockfiles, and icons via canonical
//!   `scripts/app_catalog.py` while completely ignoring foreign `Makefile`s and
//!   `TestJobDefinitions.json` custom shell jobs.
//! - **Phase 1 (Host Dependency Policy, Notices, and Locked Prefetch, zero
//!   `build.rs` or proc-macros executed):**
//!   Unconditionally runs canonical `scripts/dependency_security.py`, prepares
//!   an isolated per-app `CARGO_HOME` via canonical `scripts/app_api.py`,
//!   prefetches only locked crates into that isolated `CARGO_HOME` inside a
//!   `.cargo`-masked `bwrap` sandbox (skipped entirely when `Cargo.lock` has no
//!   external registry crates), and enforces/exports third-party notices via
//!   canonical `scripts/third_party_notices.py` using a private per-repository
//!   notice cache.
//! - **Phase 2 (Sealed Offline Compile, Unit Tests, and Stamping, zero network):**
//!   Runs a fixed SeedDesk recipe (`cargo build --release --locked --offline`,
//!   then `cargo test --release --locked --offline --workspace --all-targets`,
//!   then canonical `scripts/build_identity.py stamp`, including `objcopy`
//!   debug-section compression) inside `ToolSandbox` (`bwrap --unshare-all`,
//!   no network, no capabilities, cleared environment, bounded resources and
//!   wall-clock timeouts). Native programs read an external app's executable
//!   only inside that sealed sandbox. The repository clone (with every `.cargo`
//!   entry masked), canonical SeedDesk program, pinned Rust toolchain, notices,
//!   and Phase-1 `CARGO_HOME` are all mounted strictly read-only; only the
//!   app's isolated target directory and a short-lived ephemeral
//!   scratch/overlay are writable. Neither host `$HOME`, credentials,
//!   `SDScheduler`, nor any shared cache or other repository is visible.
//! - **Phase 3 (Host Artifact Copy, Verification, Confined Probe, and Output):**
//!   Copies each passing app's already-stamped release executable (verified
//!   regular executable file, `O_NOFOLLOW`, `O_NONBLOCK`, bounded size) into
//!   `<output>/artifacts/<app>/<binary>`, verifies its static ELF build-id slot
//!   before executing anything, runs a confined zero-network zero-write
//!   `ToolSandbox` `--seeddesk-build-id` probe, verifies frame-stall recording
//!   when the app draws a window, emits `<output>/catalog.json`, and writes
//!   schema-2 `<output>/result.json`.

use super::{
    super::GitSetup, cleanup, clone_state, BuilderPaths, Request, CATALOG_FILE,
    EXTERNAL_ARTIFACTS_DIRECTORY, RESULT_FILE, RESULT_SCHEMA,
};
use crate::{
    agent_home_directory, forget_supervised_sandbox_child, rust_inputs_following_checkout,
    spawn_supervised_sandbox_child,
};
use seeddesk_asset_repositories::{
    assets::{self, AssetKind, Source, APP_MANIFEST},
    configuration, host_input, Locations,
};
use seeddesk_core::{
    build_identity::stamped_build_id_of,
    clock::Watchdog,
    egress_proxy::{DomainEgressPolicy, EgressDecision, HostEgressServer},
    repository_apps::valid_repository_app_id,
};
use seeddesk_tool_sandbox::{Resource, ToolSandbox, BUBBLEWRAP, USER_NAMESPACE_EXEC};
use seeddesk_wait::Interest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

const PYTHON3: &str = "/usr/bin/python3";
const REPOSITORY_SETTINGS_FILE: &str = "seeddesk-app-repository.toml";
const CRATES_IO_SOURCE: &str = "registry+https://github.com/rust-lang/crates.io-index";

const MAX_SETTINGS_BYTES: u64 = 64 * 1024;
const MAX_APP_ARTIFACT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_PROBE_STDOUT_BYTES: usize = 256;
const MAX_PROBE_STDERR_BYTES: usize = 4 * 1024;
const MAX_STEP_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_FAILURE_DETAIL_BYTES: usize = 3 * 1024;

const SANDBOX_SCRATCH_TMPFS_BYTES: u64 = 1024 * 1024 * 1024;
const SANDBOX_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const PROBE_SCRATCH_TMPFS_BYTES: u64 = 64 * 1024 * 1024;

pub const DEFAULT_APP_STEP_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DEFAULT_PREFETCH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DEFAULT_HOST_HELPER_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

const EXTERNAL_STEP_WATCHDOG: Watchdog = Watchdog::named("asset_repositories.external_step");

const MINIMAL_HOST_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const PHASE2_SANDBOX_PATH: &str =
    "/toolchain/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

use super::super::sandbox_root::{self, EGRESS_SOCKET_INSIDE, MUTATOR_BIN_INSIDE};

/// The only hosts the locked prefetch reaches, on port 443: crates.io's
/// index and its download host. Every dependency of an external app comes
/// from crates.io, so nothing else is needed.
const PREFETCH_HOSTS: [&str; 2] = ["index.crates.io", "static.crates.io"];

/// Tunable timeouts for [`run_external_build_with_options`], used by tests to
/// keep timeout coverage fast while production uses [`ExternalBuildOptions::default`].
#[derive(Clone, Copy, Debug)]
pub(super) struct ExternalBuildOptions {
    pub step_timeout: Duration,
    pub prefetch_timeout: Duration,
    pub host_helper_timeout: Duration,
    pub probe_timeout: Duration,
}

impl Default for ExternalBuildOptions {
    fn default() -> Self {
        Self {
            step_timeout: DEFAULT_APP_STEP_TIMEOUT,
            prefetch_timeout: DEFAULT_PREFETCH_TIMEOUT,
            host_helper_timeout: DEFAULT_HOST_HELPER_TIMEOUT,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
        }
    }
}

/// Run the hermetic two-phase build/test pipeline, emitting <request.output>/result.json (schema 2)
/// and catalog.json if any app succeeds. Returns Ok(()) once result.json is written (including
/// repo/app failures), or Err(reason) on host failure or stop.
pub fn run_external_build(
    paths: &BuilderPaths,
    locations: &Locations,
    request: &Request<'_>,
    stop: &seeddesk_wait::Flag,
) -> Result<(), String> {
    run_external_build_with_options(
        paths,
        locations,
        request,
        stop,
        ExternalBuildOptions::default(),
    )
}

pub(super) fn run_external_build_with_options(
    paths: &BuilderPaths,
    locations: &Locations,
    request: &Request<'_>,
    stop: &seeddesk_wait::Flag,
    options: ExternalBuildOptions,
) -> Result<(), String> {
    if stop.is_raised() {
        return Err("the build was stopped".to_owned());
    }
    require_executable_file(Path::new(BUBBLEWRAP), "bubblewrap")?;
    require_executable_file(Path::new(PYTHON3), "python3")?;

    let mut build_log = BuildLog::create(request.log)?;
    build_log.line(&format!(
        "Starting hermetic external build for repository {}",
        request.repository
    ));

    verify_real_directory(request.clone, "the repository's clone")?;
    verify_real_directory(request.program, "the canonical SeedDesk program")?;
    if !request.clone.starts_with(locations.store()) {
        return Err(format!(
            "{} is not a clone in the Asset Repositories store",
            request.clone.display()
        ));
    }
    let store_canonical = fs::canonicalize(locations.store()).map_err(|error| {
        format!(
            "resolve Asset Repositories store {}: {error}",
            locations.store().display()
        )
    })?;
    let clone_canonical = fs::canonicalize(request.clone)
        .map_err(|error| format!("resolve clone {}: {error}", request.clone.display()))?;
    if !clone_canonical.starts_with(&store_canonical) {
        return Err(format!(
            "{} resolves outside the Asset Repositories store",
            request.clone.display()
        ));
    }
    let program_canonical = fs::canonicalize(request.program)
        .map_err(|error| format!("resolve program {}: {error}", request.program.display()))?;
    verify_program_scripts(&program_canonical)?;

    let seeddesk = request.seeddesk.to_owned();
    // Only an external repository's approved commit is built here.
    let Some((commit, clean)) = clone_state(locations, GitSetup::Hermetic, request.clone)? else {
        return Err(format!(
            "the clone of {} has no commit to build",
            request.repository
        ));
    };
    build_log.line(&format!(
        "Resolved repository={} commit={} seeddesk={} clean={clean}",
        request.repository, commit, seeddesk
    ));

    if !clean {
        build_log.line("Refusing build: clone holds uncommitted changes.");
        return write_repository_failure(
            request,
            &seeddesk,
            Some(&commit),
            "Its clone holds changes nobody committed, so SeedDesk cannot build it as a commit.",
            None,
        );
    }

    // Defense-in-depth: if configuration lists this external repository, refuse
    // any commit other than the person's exact approved commit.
    if let Ok(config) = configuration::read(locations) {
        if let Some(entry) = config.repository(request.repository) {
            if entry.trust.is_external()
                && entry.approved_commit.as_deref() != Some(commit.as_str())
            {
                let detail = format!(
                    "checked-out commit {commit} does not match approved commit {:?}",
                    entry.approved_commit
                );
                build_log.line(&format!("Refusing build: {detail}"));
                return write_repository_failure(
                    request,
                    &seeddesk,
                    Some(&commit),
                    "This external repository commit has not been approved for building.",
                    Some(detail),
                );
            }
        }
    }

    if let Some(failure) = check_repository_settings(
        &program_canonical,
        &clone_canonical,
        stop,
        options.host_helper_timeout,
        &mut build_log,
    )? {
        return write_repository_failure(
            request,
            &seeddesk,
            Some(&commit),
            &failure.message,
            failure.detail,
        );
    }

    let cargo_masks = discover_cargo_masks(&clone_canonical)?;
    if let Some(unsafe_path) = cargo_masks.unsafe_entry {
        let detail = format!(
            "Unsafe .cargo entry at {}; symbolic links and special files named .cargo are refused in external repositories.",
            unsafe_path.display()
        );
        build_log.line(&format!("Refusing build: {detail}"));
        return write_repository_failure(
            request,
            &seeddesk,
            Some(&commit),
            "External repository contains an unsafe .cargo link or special file.",
            Some(detail),
        );
    }
    if cargo_masks.has_masks() {
        build_log.line(&format!(
            "Discovered {} .cargo directory mask(s) and {} .cargo file mask(s) to hide in Phase 1 and Phase 2.",
            cargo_masks.directories.len(),
            cargo_masks.files.len()
        ));
    }

    let discovered = discover_external_apps(locations, request.clone, &commit)?;
    if discovered.valid_ids.is_empty() && discovered.discovery_failures.is_empty() {
        build_log.line("Repository has no applications at this commit.");
        return write_apps_result(request, &seeddesk, &commit, BTreeMap::new(), None);
    }

    let mut applications: BTreeMap<String, ExternalAppResult> = BTreeMap::new();
    for (app_id, message) in discovered.discovery_failures {
        build_log.line(&format!("App {app_id}: static discovery failed: {message}"));
        applications.insert(
            app_id,
            ExternalAppResult::failed("SeedDesk could not read its app manifest", Some(message)),
        );
    }

    // Phase 0: statically validate every discovered app via canonical
    // scripts/app_catalog.py without running Makefile or TestJobDefinitions.json.
    let mut validated_apps: Vec<ValidatedExternalApp> = Vec::new();
    if !discovered.valid_ids.is_empty() {
        let static_validation = validate_apps_statically(
            &program_canonical,
            &clone_canonical,
            &discovered.valid_ids,
            stop,
            options.host_helper_timeout,
            &mut build_log,
        )?;
        for app_id in &discovered.valid_ids {
            match static_validation.get(app_id) {
                Some(StaticAppEntry::Valid {
                    binary,
                    noninteractive,
                    unlisted,
                    external_crates,
                }) => {
                    validated_apps.push(ValidatedExternalApp {
                        identifier: app_id.clone(),
                        binary: binary.clone(),
                        noninteractive: *noninteractive,
                        unlisted: *unlisted,
                        external_crates: external_crates.clone(),
                    });
                }
                Some(StaticAppEntry::Invalid { error }) => {
                    build_log.line(&format!("App {app_id}: static validation failed: {error}"));
                    applications.insert(
                        app_id.clone(),
                        ExternalAppResult::failed(
                            "SeedDesk could not validate its app metadata",
                            Some(error.clone()),
                        ),
                    );
                }
                None => {
                    applications.insert(
                        app_id.clone(),
                        ExternalAppResult::failed(
                            "SeedDesk could not validate its app metadata",
                            Some("app validation produced no result".to_owned()),
                        ),
                    );
                }
            }
        }
    }

    if validated_apps.is_empty() {
        return write_apps_result(request, &seeddesk, &commit, applications, None);
    }

    let toolchain_canonical = select_pinned_toolchain_dir(&program_canonical)?;
    build_log.line(&format!(
        "Using pinned Rust toolchain at {}",
        toolchain_canonical.display()
    ));

    // Prepare isolated per-repository build root (never shared with SeedDesk or
    // any other asset repository).
    create_dir_all_private(&paths.home)?;
    let repo_build_root = paths.external_build_root(request.repository);
    ensure_private_directory_chain(&paths.home, &repo_build_root)?;
    let targets_root = repo_build_root.join("targets");
    let cargo_homes_root = repo_build_root.join("cargo-homes");
    let notices_root = repo_build_root.join("notices");
    let notice_cache_dir = repo_build_root.join("notice-cache");
    for subdir in [
        &targets_root,
        &cargo_homes_root,
        &notices_root,
        &notice_cache_dir,
    ] {
        ensure_private_directory_chain(&repo_build_root, subdir)?;
    }

    fs::create_dir_all(request.output).map_err(|error| {
        format!(
            "make output directory {}: {error}",
            request.output.display()
        )
    })?;
    let artifacts_root = request.output.join(EXTERNAL_ARTIFACTS_DIRECTORY);
    ensure_private_directory_chain(request.output, &artifacts_root)?;

    let mut passed_app_ids: Vec<String> = Vec::new();
    for app in &validated_apps {
        if stop.is_raised() {
            return Err("the build was stopped".to_owned());
        }
        build_log.line(&format!(
            "=== Building external app {} (binary={}) ===",
            app.identifier, app.binary
        ));
        let outcome = build_one_external_app(
            ExternalAppContext {
                repository: request.repository.as_str(),
                seeddesk: &seeddesk,
                commit: &commit,
                program_canonical: &program_canonical,
                clone_canonical: &clone_canonical,
                toolchain_canonical: &toolchain_canonical,
                cargo_masks: &cargo_masks,
                repo_build_root: &repo_build_root,
                notice_cache_dir: &notice_cache_dir,
                artifacts_root: &artifacts_root,
                stop,
                options,
            },
            app,
            &mut build_log,
        )?;
        match outcome {
            Ok(built) => {
                build_log.line(&format!(
                    "App {} passed hermetic build, unit tests, and build-id verification.",
                    app.identifier
                ));
                passed_app_ids.push(app.identifier.clone());
                applications.insert(
                    app.identifier.clone(),
                    ExternalAppResult::built(built.executable, built.build_inputs),
                );
            }
            Err(failure) => {
                build_log.line(&format!(
                    "App {} failed: {}",
                    app.identifier, failure.message
                ));
                applications.insert(
                    app.identifier.clone(),
                    ExternalAppResult {
                        executable: None,
                        build_inputs: None,
                        failed: Some(failure),
                    },
                );
            }
        }
    }

    let catalog = if !passed_app_ids.is_empty() {
        let catalog_path = request.output.join(CATALOG_FILE);
        match write_external_catalog(
            &program_canonical,
            &clone_canonical,
            request.host_input,
            &commit,
            &catalog_path,
            &passed_app_ids,
            stop,
            options.host_helper_timeout,
            &mut build_log,
        )? {
            Ok(()) => Some(catalog_path),
            Err(error) => {
                build_log.line(&format!("Failed to write repository catalog: {error}"));
                return write_repository_failure(
                    request,
                    &seeddesk,
                    Some(&commit),
                    "SeedDesk could not assemble the repository's app catalog.",
                    Some(error),
                );
            }
        }
    } else {
        None
    };

    write_apps_result(request, &seeddesk, &commit, applications, catalog)
}

struct ExternalAppContext<'a> {
    repository: &'a str,
    seeddesk: &'a str,
    commit: &'a str,
    program_canonical: &'a Path,
    clone_canonical: &'a Path,
    toolchain_canonical: &'a Path,
    cargo_masks: &'a CargoMasks,
    repo_build_root: &'a Path,
    notice_cache_dir: &'a Path,
    artifacts_root: &'a Path,
    stop: &'a seeddesk_wait::Flag,
    options: ExternalBuildOptions,
}

struct BuiltExternalApp {
    executable: PathBuf,
    build_inputs: String,
}

fn build_one_external_app(
    ctx: ExternalAppContext<'_>,
    app: &ValidatedExternalApp,
    build_log: &mut BuildLog,
) -> Result<Result<BuiltExternalApp, ExternalFailure>, String> {
    let app_dir = ctx.clone_canonical.join(&app.identifier);
    let manifest_path = app_dir.join("Cargo.toml");

    let target_dir = ctx.repo_build_root.join("targets").join(&app.identifier);
    let cargo_home_dir = ctx
        .repo_build_root
        .join("cargo-homes")
        .join(&app.identifier);
    let notices_dir = ctx.repo_build_root.join("notices").join(&app.identifier);

    let _target_guard = cleanup::prepare_output(ctx.repo_build_root, &target_dir)
        .map_err(|error| format!("prepare isolated target {}: {error}", target_dir.display()))?;
    let _cargo_guard =
        cleanup::prepare_output(ctx.repo_build_root, &cargo_home_dir).map_err(|error| {
            format!(
                "prepare isolated cargo home {}: {error}",
                cargo_home_dir.display()
            )
        })?;
    let _notices_guard =
        cleanup::prepare_output(ctx.repo_build_root, &notices_dir).map_err(|error| {
            format!(
                "prepare isolated notices {}: {error}",
                notices_dir.display()
            )
        })?;

    let target_canonical = fs::canonicalize(&target_dir)
        .map_err(|error| format!("resolve isolated target {}: {error}", target_dir.display()))?;
    let cargo_home_canonical = fs::canonicalize(&cargo_home_dir).map_err(|error| {
        format!(
            "resolve isolated cargo home {}: {error}",
            cargo_home_dir.display()
        )
    })?;
    let notices_canonical = fs::canonicalize(&notices_dir).map_err(|error| {
        format!(
            "resolve isolated notices {}: {error}",
            notices_dir.display()
        )
    })?;

    // Phase 1a: unconditional host dependency security policy check
    // (30-day release age, OSV advisories, crates.io checksum verification,
    // SeedDesk-only audits.toml). Never runs foreign code.
    build_log.line(&format!(
        "[Phase 1a] Checking dependency security policy for {}",
        app.identifier
    ));
    let dep_outcome = run_dependency_security_check(
        ctx.program_canonical,
        &manifest_path,
        ctx.stop,
        ctx.options.prefetch_timeout,
        build_log,
    )?;
    if let Err(failure) = dep_outcome {
        return Ok(Err(failure));
    }

    // Phase 1b: prepare isolated app-api CARGO_HOME (--source-only so the
    // immutable canonical program tree is never written to).
    build_log.line(&format!(
        "[Phase 1b] Preparing isolated app-api CARGO_HOME for {}",
        app.identifier
    ));
    let api_outcome = run_app_api_cargo_home(
        ctx.program_canonical,
        &manifest_path,
        &cargo_home_canonical,
        ctx.stop,
        ctx.options.host_helper_timeout,
        build_log,
    )?;
    if let Err(failure) = api_outcome {
        return Ok(Err(failure));
    }

    // Phase 1c: prefetch ONLY locked crates into the isolated CARGO_HOME inside
    // a minimal `.cargo`-masked bwrap sandbox. Skipped when Cargo.lock has no
    // external registry crates so zero-dependency apps build strictly offline.
    if app.external_crates.is_empty() {
        build_log.line(&format!(
            "[Phase 1c] App {} has no external registry crates; skipping network prefetch.",
            app.identifier
        ));
    } else {
        build_log.line(&format!(
            "[Phase 1c] Prefetching {} locked crate(s) into isolated CARGO_HOME for {}",
            app.external_crates.len(),
            app.identifier
        ));
        seed_verified_host_crates(&app.external_crates, &cargo_home_canonical, build_log);
        let fetch_outcome = run_phase1_cargo_fetch(
            ctx.program_canonical,
            ctx.clone_canonical,
            ctx.toolchain_canonical,
            ctx.cargo_masks,
            &manifest_path,
            &cargo_home_canonical,
            ctx.stop,
            ctx.options.prefetch_timeout,
            build_log,
        )?;
        if let Err(failure) = fetch_outcome {
            return Ok(Err(failure));
        }
    }

    // Phase 1d: enforce and export third-party notices using a private HOME
    // pointing `.cargo` at this app's isolated CARGO_HOME and a private
    // per-repository notice cache.
    build_log.line(&format!(
        "[Phase 1d] Checking and exporting third-party notices for {}",
        app.identifier
    ));
    let notices_outcome = run_third_party_notices(
        ctx.program_canonical,
        &app_dir,
        &cargo_home_canonical,
        &notices_canonical,
        ctx.notice_cache_dir,
        ctx.stop,
        ctx.options.host_helper_timeout,
        build_log,
    )?;
    if let Err(failure) = notices_outcome {
        return Ok(Err(failure));
    }

    build_log.line(&format!(
        "[Phase 2a] Compiling {} inside sealed offline sandbox",
        app.identifier
    ));
    let package_directory = format!("app-repositories/{}/{}", ctx.repository, app.identifier);
    let build_args = vec![
        OsString::from("build"),
        OsString::from("--release"),
        OsString::from("--locked"),
        OsString::from("--offline"),
        OsString::from("--manifest-path"),
        manifest_path.as_os_str().to_owned(),
        OsString::from("--target-dir"),
        OsString::from("/target"),
    ];
    let build_outcome = run_phase2_sealed_step(
        Phase2Spec {
            step_label: "cargo build",
            program_canonical: ctx.program_canonical,
            clone_canonical: ctx.clone_canonical,
            toolchain_canonical: ctx.toolchain_canonical,
            cargo_masks: ctx.cargo_masks,
            cargo_home_canonical: &cargo_home_canonical,
            notices_canonical: &notices_canonical,
            target_canonical: &target_canonical,
            package_directory: &package_directory,
            extra_env: &[],
            program: "/toolchain/bin/cargo",
            arguments: &build_args,
            stop: ctx.stop,
            timeout: ctx.options.step_timeout,
        },
        build_log,
    )?;
    if let Err(failure) = build_outcome {
        return Ok(Err(failure));
    }

    build_log.line(&format!(
        "[Phase 2b] Running Rust unit tests for {} inside sealed offline sandbox",
        app.identifier
    ));
    let test_args = vec![
        OsString::from("test"),
        OsString::from("--release"),
        OsString::from("--locked"),
        OsString::from("--offline"),
        OsString::from("--workspace"),
        OsString::from("--all-targets"),
        OsString::from("--manifest-path"),
        manifest_path.as_os_str().to_owned(),
        OsString::from("--target-dir"),
        OsString::from("/target"),
    ];
    let test_extra_env = [(
        OsString::from("SEEDDESK_BUILD_ID"),
        OsString::from(ctx.commit),
    )];
    let test_outcome = run_phase2_sealed_step(
        Phase2Spec {
            step_label: "cargo test",
            program_canonical: ctx.program_canonical,
            clone_canonical: ctx.clone_canonical,
            toolchain_canonical: ctx.toolchain_canonical,
            cargo_masks: ctx.cargo_masks,
            cargo_home_canonical: &cargo_home_canonical,
            notices_canonical: &notices_canonical,
            target_canonical: &target_canonical,
            package_directory: &package_directory,
            extra_env: &test_extra_env,
            program: "/toolchain/bin/cargo",
            arguments: &test_args,
            stop: ctx.stop,
            timeout: ctx.options.step_timeout,
        },
        build_log,
    )?;
    if let Err(failure) = test_outcome {
        return Ok(Err(failure));
    }

    // Phase 2c: stamp build identity (and compress debug sections) inside the
    // sealed offline sandbox so no native host tool reads untrusted ELF bytes
    // outside it.
    build_log.line(&format!(
        "[Phase 2c] Stamping the build identity of {} inside sealed offline sandbox",
        app.identifier
    ));
    let stamp_args = vec![
        OsString::from("-I"),
        OsString::from("-B"),
        ctx.program_canonical
            .join("scripts/build_identity.py")
            .into_os_string(),
        OsString::from("stamp"),
        OsString::from("--build-id"),
        OsString::from(ctx.commit),
        OsString::from("--shared-build-id"),
        OsString::from(ctx.seeddesk),
        OsString::from("--"),
        OsString::from(format!("/target/release/{}", app.binary)),
    ];
    let stamp_outcome = run_phase2_sealed_step(
        Phase2Spec {
            step_label: "build-identity-stamp",
            program_canonical: ctx.program_canonical,
            clone_canonical: ctx.clone_canonical,
            toolchain_canonical: ctx.toolchain_canonical,
            cargo_masks: ctx.cargo_masks,
            cargo_home_canonical: &cargo_home_canonical,
            notices_canonical: &notices_canonical,
            target_canonical: &target_canonical,
            package_directory: &package_directory,
            extra_env: &[],
            program: PYTHON3,
            arguments: &stamp_args,
            stop: ctx.stop,
            timeout: ctx.options.host_helper_timeout,
        },
        build_log,
    )?;
    if let Err(failure) = stamp_outcome {
        return Ok(Err(ExternalFailure::new(
            "Its payload is not one SeedDesk can install",
            failure.detail.or_else(|| {
                Some("scripts/build_identity.py stamp refused the release executable".to_owned())
            }),
        )));
    }

    build_log.line(&format!(
        "[Phase 3] Copying and verifying release payload for {}",
        app.identifier
    ));
    let copied_binary = match copy_release_artifact(
        &target_canonical,
        ctx.artifacts_root,
        &app.identifier,
        &app.binary,
    ) {
        Ok(path) => path,
        Err(detail) => {
            return Ok(Err(ExternalFailure::new(
                "Its payload is not one SeedDesk can install",
                Some(detail),
            )));
        }
    };

    if let Err(failure) = verify_payload(
        ctx.program_canonical,
        &copied_binary,
        app,
        ctx.commit,
        ctx.stop,
        ctx.options,
        build_log,
    )? {
        let _ = fs::remove_file(&copied_binary);
        return Ok(Err(failure));
    }

    let build_inputs = compute_build_inputs(
        ctx.repository,
        &app.identifier,
        ctx.seeddesk,
        ctx.commit,
        &copied_binary,
    )?;

    Ok(Ok(BuiltExternalApp {
        executable: copied_binary,
        build_inputs,
    }))
}

#[derive(Default)]
pub(super) struct CargoMasks {
    directories: Vec<PathBuf>,
    files: Vec<PathBuf>,
    unsafe_entry: Option<PathBuf>,
}

impl CargoMasks {
    fn has_masks(&self) -> bool {
        !self.directories.is_empty() || !self.files.is_empty()
    }
}

/// Walk `clone_root` without following symbolic links to find every `.cargo`
/// entry that must be masked before Cargo inspects or compiles the repository.
/// Refuses any symbolic link or special file named `.cargo`.
fn discover_cargo_masks(clone_root: &Path) -> Result<CargoMasks, String> {
    let mut masks = CargoMasks::default();
    fn walk(root: &Path, dir: &Path, depth: usize, masks: &mut CargoMasks) -> Result<(), String> {
        let mut children: Vec<_> = fs::read_dir(dir)
            .map_err(|error| format!("read clone directory {}: {error}", dir.display()))?
            .collect::<io::Result<Vec<_>>>()
            .map_err(|error| format!("list clone directory {}: {error}", dir.display()))?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            let name = child.file_name();
            let path = child.path();
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("inspect clone entry {}: {error}", path.display()))?;
            if depth == 0
                && name == ".git"
                && metadata.is_dir()
                && !metadata.file_type().is_symlink()
            {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|error| {
                    format!("compute relative clone path {}: {error}", path.display())
                })?
                .to_path_buf();
            if name == ".cargo" {
                if metadata.file_type().is_symlink() {
                    masks.unsafe_entry = Some(rel);
                    return Ok(());
                } else if metadata.is_dir() {
                    masks.directories.push(rel);
                    // No need to descend below a directory masked as a whole.
                    continue;
                } else if metadata.is_file() {
                    masks.files.push(rel);
                    continue;
                } else {
                    masks.unsafe_entry = Some(rel);
                    return Ok(());
                }
            }
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                walk(root, &path, depth + 1, masks)?;
                if masks.unsafe_entry.is_some() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
    walk(clone_root, clone_root, 0, &mut masks)?;
    Ok(masks)
}

#[derive(Deserialize)]
struct ParsedRepositorySettings {
    ok: bool,
    #[serde(default)]
    dependency_policy: bool,
    #[serde(default)]
    error: Option<String>,
}

/// Inspect <clone>/seeddesk-app-repository.toml on the host without following symlinks. Returns
/// Ok(Some(failure)) fail-closed on dependency_policy = false, symlinks, oversized files, or
/// malformed TOML.
fn check_repository_settings(
    program_canonical: &Path,
    clone_canonical: &Path,
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    build_log: &mut BuildLog,
) -> Result<Option<ExternalFailure>, String> {
    let settings_path = clone_canonical.join(REPOSITORY_SETTINGS_FILE);
    let metadata = match fs::symlink_metadata(&settings_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Ok(Some(ExternalFailure::new(
                "SeedDesk could not read seeddesk-app-repository.toml.",
                Some(error.to_string()),
            )));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        let detail = format!(
            "{REPOSITORY_SETTINGS_FILE} in an external repository must be a regular file, never a symbolic link or special file."
        );
        build_log.line(&format!("Refusing build: {detail}"));
        return Ok(Some(ExternalFailure::new(
            "seeddesk-app-repository.toml must be a regular file.",
            Some(detail),
        )));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&settings_path)
        .map_err(|error| format!("open {}: {error}", settings_path.display()))?;
    let opened_meta = file
        .metadata()
        .map_err(|error| format!("stat {}: {error}", settings_path.display()))?;
    if !opened_meta.is_file() {
        return Ok(Some(ExternalFailure::new(
            "seeddesk-app-repository.toml must be a regular file.",
            None,
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", settings_path.display()))?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        let detail =
            format!("{REPOSITORY_SETTINGS_FILE} exceeds the {MAX_SETTINGS_BYTES}-byte limit.");
        build_log.line(&format!("Refusing build: {detail}"));
        return Ok(Some(ExternalFailure::new(
            "seeddesk-app-repository.toml is too large.",
            Some(detail),
        )));
    }

    const PARSE_SETTINGS_SCRIPT: &str = r#"
import json, sys
sys.path.insert(0, sys.argv[1])
import app_location
data = sys.stdin.buffer.read()
try:
    settings = app_location.parse_settings(data, "seeddesk-app-repository.toml")
except app_location.HostInputError as error:
    print(json.dumps({"ok": False, "error": str(error)}))
else:
    print(json.dumps({"ok": True, "dependency_policy": bool(settings.dependency_policy)}))
"#;

    let mut command = minimal_python_command(&[
        OsString::from("-I"),
        OsString::from("-B"),
        OsString::from("-c"),
        OsString::from(PARSE_SETTINGS_SCRIPT),
        program_canonical.join("scripts").into_os_string(),
    ]);
    let output = run_supervised_command(
        &mut command,
        Some(&bytes),
        stop,
        timeout,
        64 * 1024,
        64 * 1024,
    )?;
    if output.stopped {
        return Err("the build was stopped".to_owned());
    }
    if output.timed_out || output.exit_code != Some(0) {
        return Err(format!(
            "failed to parse {REPOSITORY_SETTINGS_FILE}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let parsed: ParsedRepositorySettings =
        serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "invalid settings parser output: {error} ({})",
                String::from_utf8_lossy(&output.stdout).trim()
            )
        })?;
    if !parsed.ok {
        let detail = parsed
            .error
            .unwrap_or_else(|| "invalid seeddesk-app-repository.toml".to_owned());
        build_log.line(&format!("Refusing build: {detail}"));
        return Ok(Some(ExternalFailure::new(
            "seeddesk-app-repository.toml is not valid.",
            Some(detail),
        )));
    }
    if !parsed.dependency_policy {
        let detail = "External repositories cannot disable SeedDesk's dependency security policy (dependency_policy = false in seeddesk-app-repository.toml).".to_owned();
        build_log.line(&format!("Refusing build: {detail}"));
        return Ok(Some(ExternalFailure::new(
            "External repositories cannot disable SeedDesk's dependency security policy.",
            Some(detail),
        )));
    }
    Ok(None)
}

struct DiscoveredApps {
    valid_ids: Vec<String>,
    discovery_failures: BTreeMap<String, String>,
}

fn discover_external_apps(
    locations: &Locations,
    clone: &Path,
    commit: &str,
) -> Result<DiscoveredApps, String> {
    let source = super::super::committed_assets::Committed::open(locations, clone, commit)?;
    let discovered = assets::discover_source(&source)?;
    let mut valid_ids = BTreeSet::new();
    for package in discovered.packages {
        if package.kind == AssetKind::Application && valid_repository_app_id(&package.id) {
            valid_ids.insert(package.id);
        }
    }
    let mut discovery_failures = BTreeMap::new();
    for problem in discovered.problems {
        if source
            .kind(&problem.directory.join(APP_MANIFEST))?
            .is_some()
        {
            if let Some(id) = problem
                .directory
                .to_str()
                .filter(|id| valid_repository_app_id(id))
            {
                if !valid_ids.contains(id) {
                    discovery_failures.insert(id.to_owned(), problem.message);
                }
            }
        }
    }
    Ok(DiscoveredApps {
        valid_ids: valid_ids.into_iter().collect(),
        discovery_failures,
    })
}

#[derive(Clone, Debug, Deserialize)]
struct LockedExternalCrate {
    name: String,
    version: String,
    source: String,
    #[serde(default)]
    checksum: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum StaticAppEntry {
    Valid {
        binary: String,
        noninteractive: bool,
        unlisted: bool,
        external_crates: Vec<LockedExternalCrate>,
    },
    Invalid {
        error: String,
    },
}

struct ValidatedExternalApp {
    identifier: String,
    binary: String,
    noninteractive: bool,
    unlisted: bool,
    external_crates: Vec<LockedExternalCrate>,
}

/// Python helper invoking app_catalog.read_app while allowing external apps to omit Makefile. An
/// existing Makefile is still inspected untouched (rejecting symlinks or special files fail-closed)
/// but ignored and never executed.
const PYTHON_READ_EXTERNAL_APP_HELPER: &str = r#"
def _read_external_app(app_catalog, app_dir):
    if app_dir.is_symlink() or not app_dir.is_dir():
        raise app_catalog.CatalogError(f"app directory {app_dir} must be a real directory")
    makefile = app_dir / "Makefile"
    if os.path.lexists(makefile):
        return app_catalog.read_app(app_dir)
    orig_lexists = os.path.lexists
    orig_metadata = app_catalog._metadata
    fake_stat = os.stat_result((stat.S_IFREG | 0o644, 0, 0, 1, 0, 0, 0, 0, 0, 0))
    def _lexists(path):
        if Path(path) == makefile:
            return True
        return orig_lexists(path)
    def _metadata(path, label):
        if Path(path) == makefile:
            return fake_stat
        return orig_metadata(path, label)
    os.path.lexists = _lexists
    app_catalog._metadata = _metadata
    try:
        return app_catalog.read_app(app_dir)
    finally:
        os.path.lexists = orig_lexists
        app_catalog._metadata = orig_metadata
"#;

fn validate_apps_statically(
    program_canonical: &Path,
    clone_canonical: &Path,
    app_ids: &[String],
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    build_log: &mut BuildLog,
) -> Result<BTreeMap<String, StaticAppEntry>, String> {
    let script = format!(
        r#"
import json, os, stat, sys, tomllib
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import app_catalog
{PYTHON_READ_EXTERNAL_APP_HELPER}
clone_root = Path(sys.argv[2])
results = {{}}
for app_id in sys.argv[3:]:
    app_dir = clone_root / app_id
    try:
        app = _read_external_app(app_catalog, app_dir)
        lock_bytes = (app_dir / "Cargo.lock").read_bytes()
        lock_doc = tomllib.loads(lock_bytes.decode("utf-8"))
        external_crates = []
        for pkg in lock_doc.get("package", []):
            if not isinstance(pkg, dict):
                continue
            source = pkg.get("source")
            if isinstance(source, str) and source:
                external_crates.append({{
                    "name": str(pkg.get("name", "")),
                    "version": str(pkg.get("version", "")),
                    "source": source,
                    "checksum": pkg.get("checksum") if isinstance(pkg.get("checksum"), str) else None,
                }})
        results[app_id] = {{
            "status": "valid",
            "binary": app.binary,
            "noninteractive": bool(app.noninteractive),
            "unlisted": bool(app.unlisted),
            "external_crates": external_crates,
        }}
    except (app_catalog.CatalogError, OSError, UnicodeDecodeError, tomllib.TOMLDecodeError, ValueError) as error:
        results[app_id] = {{"status": "invalid", "error": str(error)}}
print(json.dumps(results))
"#
    );

    let mut args = vec![
        OsString::from("-I"),
        OsString::from("-B"),
        OsString::from("-c"),
        OsString::from(script),
        program_canonical.join("scripts").into_os_string(),
        clone_canonical.as_os_str().to_owned(),
    ];
    for app_id in app_ids {
        args.push(OsString::from(app_id));
    }

    let mut command = minimal_python_command(&args);
    let output = run_supervised_command(&mut command, None, stop, timeout, 256 * 1024, 64 * 1024)?;
    if output.stopped {
        return Err("the build was stopped".to_owned());
    }
    if output.timed_out {
        return Err("static app catalog validation timed out".to_owned());
    }
    if output.exit_code != Some(0) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        build_log.block("static-validation-stderr", stderr.as_bytes());
        return Err(format!(
            "static app catalog validation failed (exit {:?}): {}",
            output.exit_code,
            stderr.trim()
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "cannot decode static app validation output: {error} ({})",
            String::from_utf8_lossy(&output.stdout).trim()
        )
    })
}

fn run_dependency_security_check(
    program_canonical: &Path,
    manifest_path: &Path,
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    build_log: &mut BuildLog,
) -> Result<Result<(), ExternalFailure>, String> {
    let mut command = minimal_python_command(&[
        OsString::from("-I"),
        OsString::from("-B"),
        program_canonical
            .join("scripts/dependency_security.py")
            .into_os_string(),
        OsString::from("--manifest"),
        manifest_path.as_os_str().to_owned(),
    ]);
    if let Some(supplied) = std::env::var_os("SEEDDESK_CRATE_STANDING_SUPPLIED") {
        if !supplied.is_empty() {
            command.env("SEEDDESK_CRATE_STANDING_SUPPLIED", supplied);
        }
    }
    let output = run_supervised_command(
        &mut command,
        None,
        stop,
        timeout,
        MAX_STEP_OUTPUT_BYTES,
        MAX_STEP_OUTPUT_BYTES,
    )?;
    if output.stopped {
        return Err("the build was stopped".to_owned());
    }
    let combined = combine_output(&output.stdout, &output.stderr);
    build_log.block("dependency-security", &combined);
    if output.timed_out {
        return Ok(Err(ExternalFailure::new(
            "Dependency security verification timed out",
            bounded_tail(&combined),
        )));
    }
    if output.exit_code != Some(0) {
        return Ok(Err(ExternalFailure::new(
            "SeedDesk's dependency security policy refused its locked dependencies",
            bounded_tail(&combined),
        )));
    }
    Ok(Ok(()))
}

fn run_app_api_cargo_home(
    program_canonical: &Path,
    manifest_path: &Path,
    cargo_home_canonical: &Path,
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    build_log: &mut BuildLog,
) -> Result<Result<(), ExternalFailure>, String> {
    let mut command = minimal_python_command(&[
        OsString::from("-I"),
        OsString::from("-B"),
        program_canonical
            .join("scripts/app_api.py")
            .into_os_string(),
        OsString::from("cargo-home"),
        OsString::from("--root"),
        program_canonical.as_os_str().to_owned(),
        OsString::from("--manifest"),
        manifest_path.as_os_str().to_owned(),
        OsString::from("--cargo-home"),
        cargo_home_canonical.as_os_str().to_owned(),
        OsString::from("--source-only"),
    ]);
    let output = run_supervised_command(
        &mut command,
        None,
        stop,
        timeout,
        MAX_STEP_OUTPUT_BYTES,
        MAX_STEP_OUTPUT_BYTES,
    )?;
    if output.stopped {
        return Err("the build was stopped".to_owned());
    }
    let combined = combine_output(&output.stdout, &output.stderr);
    if !combined.is_empty() {
        build_log.block("app-api-cargo-home", &combined);
    }
    if output.timed_out {
        return Ok(Err(ExternalFailure::new(
            "Preparing isolated Cargo configuration timed out",
            bounded_tail(&combined),
        )));
    }
    if output.exit_code != Some(0) {
        return Ok(Err(ExternalFailure::new(
            "SeedDesk could not prepare the app's isolated Cargo configuration",
            bounded_tail(&combined),
        )));
    }
    Ok(Ok(()))
}

/// Best-effort cache seeding: copy only regular .crate files whose SHA-256 matches Cargo.lock into
/// isolated CARGO_HOME without symlinking or modifying host $HOME. Missing or mismatched entries
/// are ignored so cargo fetch retrieves them.
fn seed_verified_host_crates(
    crates: &[LockedExternalCrate],
    cargo_home_canonical: &Path,
    build_log: &mut BuildLog,
) {
    let Ok(host_home) = agent_home_directory() else {
        return;
    };
    let host_cargo = std::env::var_os("CARGO_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| host_home.join(".cargo"));
    let host_cache_root = host_cargo.join("registry/cache");
    let Ok(index_dirs) = fs::read_dir(&host_cache_root) else {
        return;
    };
    let mut cache_subdirs = Vec::new();
    for entry in index_dirs.flatten() {
        let path = entry.path();
        if fs::symlink_metadata(&path)
            .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        {
            cache_subdirs.push((entry.file_name(), path));
        }
    }
    cache_subdirs.sort_by(|a, b| a.0.cmp(&b.0));
    if cache_subdirs.is_empty() {
        return;
    }

    let mut seeded = 0usize;
    for locked in crates {
        if locked.source != CRATES_IO_SOURCE {
            continue;
        }
        let Some(expected_sha) = locked.checksum.as_deref() else {
            continue;
        };
        if !is_sha256_hex(expected_sha) {
            continue;
        }
        let filename = format!("{}-{}.crate", locked.name, locked.version);
        if filename.contains('/') || filename.contains('\0') {
            continue;
        }
        for (subdir_name, subdir_path) in &cache_subdirs {
            let candidate = subdir_path.join(&filename);
            let Ok(meta) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            if sha256_file(&candidate).ok().as_deref() != Some(expected_sha) {
                continue;
            }
            let dest_dir = cargo_home_canonical
                .join("registry/cache")
                .join(subdir_name);
            if create_dir_all_private(&dest_dir).is_err() {
                continue;
            }
            let dest_file = dest_dir.join(&filename);
            if fs::copy(&candidate, &dest_file).is_ok() {
                seeded += 1;
                break;
            }
        }
    }
    if seeded > 0 {
        build_log.line(&format!(
            "Seeded {seeded} checksum-verified .crate archive(s) into isolated CARGO_HOME."
        ));
    }
}

/// Phase 1 locked crate prefetch inside a minimal `bwrap` sandbox that mounts
/// `<clone>` read-only with EVERY `.cargo` entry masked, mounts `<program>` and
/// the pinned toolchain read-only, hides host `$HOME`, and mounts ONLY
/// `<cargo_home_canonical>` read-write. `cargo fetch` executes zero `build.rs`
/// and zero proc-macros. The sandbox has no network of its own: its one way
/// out is a host egress proxy admitting only [`PREFETCH_HOSTS`] on port 443,
/// which Cargo reaches through the running Mutator's loopback bridge, so the
/// prefetch never reaches this computer, its networks or any other host.
/// Every connection the proxy refused is named in the build log and in the
/// failure.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_phase1_cargo_fetch(
    program_canonical: &Path,
    clone_canonical: &Path,
    toolchain_canonical: &Path,
    cargo_masks: &CargoMasks,
    manifest_path: &Path,
    cargo_home_canonical: &Path,
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    build_log: &mut BuildLog,
) -> Result<Result<(), ExternalFailure>, String> {
    // Uses system tempdir (not build root) to stay within Unix socket path length limits; proxy
    // requires 0700.
    let folder = tempfile::Builder::new()
        .prefix("seeddesk-prefetch-")
        .tempdir()
        .map_err(|error| format!("create a folder for the prefetch proxy: {error}"))?;
    let socket = folder.path().join("proxy.sock");
    let policy = DomainEgressPolicy::allow_only(PREFETCH_HOSTS.map(str::to_owned))
        .map_err(|error| format!("prepare the prefetch proxy's hosts: {error:#}"))?;
    let mut server = HostEgressServer::start(&socket, policy, None)
        .map_err(|error| format!("start the prefetch proxy: {error:#}"))?;
    let image = crate::gate::pinned_client_descriptors()
        .map_err(|error| format!("pin the running Mutator for the prefetch bridge: {error:#}"))?[0];

    let mut command = bwrap_launcher_command();
    command.env_clear().args([
        "--die-with-parent",
        "--new-session",
        "--unshare-user-try",
        "--unshare-net",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--cap-drop",
        "ALL",
    ]);
    sandbox_root::bind_installed_system(&mut command)?;
    command.args([
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--size",
        &SANDBOX_SCRATCH_TMPFS_BYTES.to_string(),
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/run",
        "--tmpfs",
        "/ephemeral-home",
    ]);
    // Bind-mounts the running Mutator via fd 3 so on-disk binary replacement cannot affect it.
    command
        .arg("--ro-bind")
        .arg(&socket)
        .arg(EGRESS_SOCKET_INSIDE);
    command.args(["--ro-bind-fd", "3", MUTATOR_BIN_INSIDE]);
    // SAFETY: the hook uses only async-signal-safe calls on descriptors this
    // process owns, and hands the child a descriptor bubblewrap closes once
    // it has bound it.
    unsafe {
        command.pre_exec(move || {
            let handed = if image == 3 {
                libc::fcntl(3, libc::F_SETFD, 0)
            } else {
                libc::dup2(image, 3)
            };
            if handed == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    command
        .arg("--ro-bind")
        .arg(program_canonical)
        .arg(program_canonical);
    command
        .arg("--ro-bind")
        .arg(clone_canonical)
        .arg(clone_canonical);
    command.args(cargo_mask_arguments(clone_canonical, cargo_masks));
    command
        .arg("--ro-bind")
        .arg(toolchain_canonical)
        .arg("/toolchain");
    command
        .arg("--bind")
        .arg(cargo_home_canonical)
        .arg(cargo_home_canonical);
    command.args(["--remount-ro", "/", "--clearenv"]);

    for (key, value) in [
        ("HOME", "/ephemeral-home"),
        ("TMPDIR", "/tmp"),
        ("LANG", "C.UTF-8"),
        ("LC_ALL", "C.UTF-8"),
        ("PATH", PHASE2_SANDBOX_PATH),
        ("RUSTC", "/toolchain/bin/rustc"),
        ("RUSTUP_AUTO_INSTALL", "0"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("CARGO_TERM_COLOR", "never"),
    ] {
        command.args(["--setenv", key, value]);
    }
    command
        .arg("--setenv")
        .arg("CARGO_HOME")
        .arg(cargo_home_canonical);
    // Cargo runs behind the bridge, which passes it the environment above
    // with its proxy variables added.
    let mut fetch: Vec<OsString> = vec![
        EGRESS_SOCKET_INSIDE.into(),
        "--".into(),
        "/toolchain/bin/cargo".into(),
        "fetch".into(),
        "--locked".into(),
        "--manifest-path".into(),
    ];
    fetch.push(manifest_path.as_os_str().to_owned());
    #[cfg(test)]
    let bridge_test_role = PHASE1_BRIDGE_TEST_ROLE.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let bridge_test_role = false;
    if bridge_test_role {
        let arguments = fetch
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let arguments = serde_json::to_string(&arguments)
            .map_err(|error| format!("encode the bridge test role's arguments: {error}"))?;
        command
            .args(["--setenv", PHASE1_BRIDGE_TEST_ARGUMENTS])
            .arg(arguments)
            .args(["--chdir", "/ephemeral-home", "--"])
            .args([
                "/bin/sh",
                "-c",
                "exec 3>&1 >/dev/null; exec \"$0\" --exact asset_repositories::builder::tests::phase1_bridge_test_role --nocapture --test-threads=1",
                MUTATOR_BIN_INSIDE,
            ]);
    } else {
        command
            .args(["--chdir", "/ephemeral-home", "--"])
            .arg(MUTATOR_BIN_INSIDE)
            .arg(crate::egress_proxy::EGRESS_BRIDGE_ARGUMENT)
            .args(&fetch);
    }

    let output = run_supervised_command(
        &mut command,
        None,
        stop,
        timeout,
        MAX_STEP_OUTPUT_BYTES,
        MAX_STEP_OUTPUT_BYTES,
    );
    let refused = server
        .events()
        .into_iter()
        .filter_map(|event| match event.decision {
            EgressDecision::DenyAndAlarm { reason } => {
                Some(format!("SeedDesk refused a connection: {reason}"))
            }
            EgressDecision::Allow | EgressDecision::SilentDeny => None,
        })
        .collect::<Vec<_>>();
    server.shutdown();
    drop(folder);
    let output = output?;
    if output.stopped {
        return Err("the build was stopped".to_owned());
    }
    // The refusals name hosts the repository chose, so they go where the
    // build's own output goes, never to the Mutator's log.
    let mut combined = combine_output(&output.stdout, &output.stderr);
    for line in &refused {
        if !combined.is_empty() && !combined.ends_with(b"\n") {
            combined.push(b'\n');
        }
        combined.extend_from_slice(line.as_bytes());
        combined.push(b'\n');
    }
    if !combined.is_empty() {
        build_log.block("phase1-cargo-fetch", &combined);
    }
    if output.timed_out {
        return Ok(Err(ExternalFailure::new(
            "Prefetching locked Cargo dependencies timed out",
            bounded_tail(&combined),
        )));
    }
    if output.exit_code != Some(0) {
        return Ok(Err(ExternalFailure::new(
            "Prefetching locked Cargo dependencies failed",
            bounded_tail(&combined),
        )));
    }
    Ok(Ok(()))
}

/// Environment variable naming the bridge's arguments for the test role
/// that stands in for the Mutator in the prefetch sandbox.
pub(super) const PHASE1_BRIDGE_TEST_ARGUMENTS: &str = "SEEDDESK_TEST_PHASE1_BRIDGE_ARGS";

#[cfg(test)]
thread_local! {
    /// Whether [`run_phase1_cargo_fetch`] starts the test executable, which
    /// is what the sandbox pins in a test, in the test role that runs the
    /// bridge, instead of as the Mutator.
    pub(super) static PHASE1_BRIDGE_TEST_ROLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[allow(clippy::too_many_arguments)]
fn run_third_party_notices(
    program_canonical: &Path,
    app_dir: &Path,
    cargo_home_canonical: &Path,
    notices_canonical: &Path,
    notice_cache_dir: &Path,
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    build_log: &mut BuildLog,
) -> Result<Result<(), ExternalFailure>, String> {
    let private_home = tempfile::Builder::new()
        .prefix("seeddesk-ext-notices-home-")
        .tempdir()
        .map_err(|error| format!("create private notice home: {error}"))?;
    std::os::unix::fs::symlink(cargo_home_canonical, private_home.path().join(".cargo"))
        .map_err(|error| format!("link isolated cargo home for notice collection: {error}"))?;

    let script_path = program_canonical.join("scripts/third_party_notices.py");

    let mut check_cmd = minimal_python_command(&[
        OsString::from("-I"),
        OsString::from("-B"),
        script_path.as_os_str().to_owned(),
        OsString::from("check"),
        OsString::from("--root"),
        program_canonical.as_os_str().to_owned(),
        OsString::from("--app-directory"),
        app_dir.as_os_str().to_owned(),
    ]);
    check_cmd
        .env("HOME", private_home.path())
        .env("SEEDDESK_SHARED_BUILD_CACHE", notice_cache_dir);
    let check_out = run_supervised_command(
        &mut check_cmd,
        None,
        stop,
        timeout,
        MAX_STEP_OUTPUT_BYTES,
        MAX_STEP_OUTPUT_BYTES,
    )?;
    if check_out.stopped {
        return Err("the build was stopped".to_owned());
    }
    let check_combined = combine_output(&check_out.stdout, &check_out.stderr);
    if !check_combined.is_empty() {
        build_log.block("third-party-notices-check", &check_combined);
    }
    if check_out.timed_out || check_out.exit_code != Some(0) {
        return Ok(Err(ExternalFailure::new(
            "Third-party notice check did not pass",
            bounded_tail(&check_combined),
        )));
    }

    let mut export_cmd = minimal_python_command(&[
        OsString::from("-I"),
        OsString::from("-B"),
        script_path.into_os_string(),
        OsString::from("export"),
        OsString::from("--root"),
        program_canonical.as_os_str().to_owned(),
        OsString::from("--app-directory"),
        app_dir.as_os_str().to_owned(),
        OsString::from("--output"),
        notices_canonical.as_os_str().to_owned(),
    ]);
    export_cmd
        .env("HOME", private_home.path())
        .env("SEEDDESK_SHARED_BUILD_CACHE", notice_cache_dir);
    let export_out = run_supervised_command(
        &mut export_cmd,
        None,
        stop,
        timeout,
        MAX_STEP_OUTPUT_BYTES,
        MAX_STEP_OUTPUT_BYTES,
    )?;
    if export_out.stopped {
        return Err("the build was stopped".to_owned());
    }
    let export_combined = combine_output(&export_out.stdout, &export_out.stderr);
    if !export_combined.is_empty() {
        build_log.block("third-party-notices-export", &export_combined);
    }
    if export_out.timed_out || export_out.exit_code != Some(0) {
        return Ok(Err(ExternalFailure::new(
            "Third-party notice export did not pass",
            bounded_tail(&export_combined),
        )));
    }
    Ok(Ok(()))
}

struct Phase2Spec<'a> {
    step_label: &'a str,
    program_canonical: &'a Path,
    clone_canonical: &'a Path,
    toolchain_canonical: &'a Path,
    cargo_masks: &'a CargoMasks,
    cargo_home_canonical: &'a Path,
    notices_canonical: &'a Path,
    target_canonical: &'a Path,
    package_directory: &'a str,
    extra_env: &'a [(OsString, OsString)],
    program: &'a str,
    arguments: &'a [OsString],
    stop: &'a seeddesk_wait::Flag,
    timeout: Duration,
}

fn run_phase2_sealed_step(
    spec: Phase2Spec<'_>,
    build_log: &mut BuildLog,
) -> Result<Result<(), ExternalFailure>, String> {
    // Ephemeral empty HOME and symlink-overlay CARGO_HOME so Phase-1 CARGO_HOME stays --ro-bind
    // while Cargo locks .package-cache and unpacks .crate tarballs into
    // /ephemeral/cargo-home/registry/src.
    let ephemeral = tempfile::Builder::new()
        .prefix("seeddesk-ext-phase2-")
        .tempdir()
        .map_err(|error| format!("create ephemeral Phase 2 scratch: {error}"))?;
    let ephemeral_canonical = fs::canonicalize(ephemeral.path())
        .map_err(|error| format!("resolve ephemeral Phase 2 scratch: {error}"))?;
    let ephemeral_home = ephemeral_canonical.join("home");
    let ephemeral_cargo_home = ephemeral_canonical.join("cargo-home");
    create_dir_all_private(&ephemeral_home)?;
    create_dir_all_private(&ephemeral_cargo_home)?;
    populate_ephemeral_cargo_home_overlay(spec.cargo_home_canonical, &ephemeral_cargo_home)?;

    let mut sandbox = ToolSandbox::new("/usr/bin/env");
    sandbox
        .arg("--")
        .arg(spec.program)
        .args(spec.arguments)
        .output_directory(spec.target_canonical, "/target")
        .scratch_limit(SANDBOX_SCRATCH_TMPFS_BYTES)
        .env("HOME", "/ephemeral/home")
        .env("TMPDIR", "/tmp")
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("PATH", PHASE2_SANDBOX_PATH)
        .env("RUSTC", "/toolchain/bin/rustc")
        .env("CARGO_HOME", "/ephemeral/cargo-home")
        .env("CARGO_TARGET_DIR", "/target")
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_TERM_COLOR", "never")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("SEEDDESK_PACKAGE_DIRECTORY", spec.package_directory)
        .env("SEEDDESK_SOURCE_DIRECTORY", spec.package_directory)
        .env("SEEDDESK_APP_NOTICE_INVENTORY", "/notices/inventory.json");
    for (key, value) in spec.extra_env {
        sandbox.env(key, value);
    }

    let cpu_limit_secs = spec.timeout.as_secs().max(1).saturating_mul(4).max(60);
    let limits = [
        (Resource::FileSize, SANDBOX_MAX_FILE_BYTES),
        (Resource::CoreDump, 0),
        (Resource::Cpu, cpu_limit_secs),
    ];
    for &(resource, maximum) in &limits {
        sandbox.limit(resource, maximum);
    }

    for path in [
        spec.program_canonical,
        spec.clone_canonical,
        spec.cargo_home_canonical,
    ] {
        reject_reserved_phase2_mount_root(path)?;
    }
    let mut phase2_mounts = Vec::<OsString>::new();
    // Canonical SeedDesk program (strictly read-only so [patch] paths resolve).
    phase2_mounts.extend([
        OsString::from("--ro-bind"),
        spec.program_canonical.as_os_str().to_owned(),
        spec.program_canonical.as_os_str().to_owned(),
    ]);
    // External repository clone (strictly read-only) with every `.cargo` entry masked.
    phase2_mounts.extend([
        OsString::from("--ro-bind"),
        spec.clone_canonical.as_os_str().to_owned(),
        spec.clone_canonical.as_os_str().to_owned(),
    ]);
    phase2_mounts.extend(cargo_mask_arguments(spec.clone_canonical, spec.cargo_masks));
    // Phase-1 isolated CARGO_HOME mounted strictly read-only.
    phase2_mounts.extend([
        OsString::from("--ro-bind"),
        spec.cargo_home_canonical.as_os_str().to_owned(),
        spec.cargo_home_canonical.as_os_str().to_owned(),
    ]);
    // Pinned Rust toolchain and exported notices, strictly read-only.
    phase2_mounts.extend([
        OsString::from("--ro-bind"),
        spec.toolchain_canonical.as_os_str().to_owned(),
        OsString::from("/toolchain"),
        OsString::from("--ro-bind"),
        spec.notices_canonical.as_os_str().to_owned(),
        OsString::from("/notices"),
    ]);
    // Ephemeral scratch overlay for empty HOME + writable CARGO_HOME lockfile/unpacking.
    phase2_mounts.extend([
        OsString::from("--bind"),
        ephemeral_canonical.as_os_str().to_owned(),
        OsString::from("/ephemeral"),
    ]);
    sandbox.mounts_before_remount(phase2_mounts);

    let mut command = sandbox
        .command()
        .map_err(|error| format!("build Phase 2 ToolSandbox command: {error}"))?;

    let output = run_supervised_command(
        &mut command,
        None,
        spec.stop,
        spec.timeout,
        MAX_STEP_OUTPUT_BYTES,
        MAX_STEP_OUTPUT_BYTES,
    )?;
    if output.stopped {
        return Err("the build was stopped".to_owned());
    }
    let combined = combine_output(&output.stdout, &output.stderr);
    build_log.block(spec.step_label, &combined);
    if output.timed_out {
        return Ok(Err(ExternalFailure::new(
            format!("{} timed out inside the offline sandbox", spec.step_label),
            bounded_tail(&combined),
        )));
    }
    if output.exit_code != Some(0) {
        return Ok(Err(ExternalFailure::new(
            format!("{} did not pass", spec.step_label),
            bounded_tail(&combined),
        )));
    }
    Ok(Ok(()))
}

fn reject_reserved_phase2_mount_root(path: &Path) -> Result<(), String> {
    let mut components = path.components();
    let (Some(Component::RootDir), Some(Component::Normal(top))) =
        (components.next(), components.next())
    else {
        return Err(format!(
            "sandbox mount path must be absolute: {}",
            path.display()
        ));
    };
    if matches!(
        top.to_str(),
        Some(
            "usr"
                | "bin"
                | "lib"
                | "lib64"
                | "etc"
                | "proc"
                | "dev"
                | "target"
                | "toolchain"
                | "notices"
                | "ephemeral"
                | "input"
        )
    ) {
        return Err(format!(
            "sandbox mount path collides with reserved root: {}",
            path.display()
        ));
    }
    Ok(())
}

/// Symlink-overlays read-only Phase-1 CARGO_HOME so Cargo can take .package-cache locks and unpack
/// crates.
fn populate_ephemeral_cargo_home_overlay(
    ro_cargo_home: &Path,
    dest_cargo_home: &Path,
) -> Result<(), String> {
    let config_file = ro_cargo_home.join("config.toml");
    if fs::symlink_metadata(&config_file)
        .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
    {
        std::os::unix::fs::symlink(&config_file, dest_cargo_home.join("config.toml"))
            .map_err(|error| format!("link config.toml into ephemeral CARGO_HOME: {error}"))?;
    }
    let local_registry = ro_cargo_home.join("seeddesk-app-api-registry");
    if fs::symlink_metadata(&local_registry)
        .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
    {
        std::os::unix::fs::symlink(
            &local_registry,
            dest_cargo_home.join("seeddesk-app-api-registry"),
        )
        .map_err(|error| {
            format!("link seeddesk-app-api-registry into ephemeral CARGO_HOME: {error}")
        })?;
    }
    for relative in ["registry/cache", "registry/index", "registry/src"] {
        let source_sub = ro_cargo_home.join(relative);
        if fs::symlink_metadata(&source_sub)
            .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        {
            mirror_cargo_cache_symlinks(
                &source_sub,
                &source_sub,
                &dest_cargo_home.join(relative),
                relative == "registry/src",
            )?;
        }
    }
    Ok(())
}

fn mirror_cargo_cache_symlinks(
    host_dir: &Path,
    sandbox_ro_dir: &Path,
    dest_dir: &Path,
    link_package_dirs: bool,
) -> Result<(), String> {
    create_dir_all_private(dest_dir)?;
    let Ok(read_dir) = fs::read_dir(host_dir) else {
        return Ok(());
    };
    let mut entries: Vec<_> = read_dir.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let host_entry = entry.path();
        let sandbox_entry = sandbox_ro_dir.join(&name);
        let dest_entry = dest_dir.join(&name);
        let Ok(meta) = fs::symlink_metadata(&host_entry) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if link_package_dirs {
                create_dir_all_private(&dest_entry)?;
                if let Ok(packages) = fs::read_dir(&host_entry) {
                    let mut packages: Vec<_> = packages.flatten().collect();
                    packages.sort_by_key(|e| e.file_name());
                    for package in packages {
                        let pkg_name = package.file_name();
                        let Ok(pkg_meta) = fs::symlink_metadata(package.path()) else {
                            continue;
                        };
                        if pkg_meta.is_dir() && !pkg_meta.file_type().is_symlink() {
                            let _ = std::os::unix::fs::symlink(
                                sandbox_entry.join(&pkg_name),
                                dest_entry.join(&pkg_name),
                            );
                        }
                    }
                }
            } else {
                mirror_cargo_cache_symlinks(&host_entry, &sandbox_entry, &dest_entry, false)?;
            }
        } else if meta.is_file() {
            let _ = std::os::unix::fs::symlink(&sandbox_entry, &dest_entry);
        }
    }
    Ok(())
}

fn copy_release_artifact(
    target_canonical: &Path,
    artifacts_root: &Path,
    app_id: &str,
    binary: &str,
) -> Result<PathBuf, String> {
    if binary.is_empty()
        || binary == "."
        || binary == ".."
        || binary.contains('/')
        || binary.contains('\0')
    {
        return Err(format!("invalid binary name {binary:?}"));
    }
    let release_dir = target_canonical.join("release");
    let release_meta = fs::symlink_metadata(&release_dir).map_err(|error| {
        format!(
            "release directory {} is missing: {error}",
            release_dir.display()
        )
    })?;
    if release_meta.file_type().is_symlink() || !release_meta.is_dir() {
        return Err(format!(
            "release directory {} is not a real directory",
            release_dir.display()
        ));
    }

    let source_path = release_dir.join(binary);
    let source_meta = fs::symlink_metadata(&source_path).map_err(|error| {
        format!(
            "release executable {} is missing: {error}",
            source_path.display()
        )
    })?;
    if source_meta.file_type().is_symlink() || !source_meta.is_file() {
        return Err(format!(
            "release executable {} must be a regular file, not a link",
            source_path.display()
        ));
    }
    if source_meta.permissions().mode() & 0o111 == 0 {
        return Err(format!(
            "release executable {} is not executable",
            source_path.display()
        ));
    }

    let mut source_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&source_path)
        .map_err(|error| format!("open release executable {}: {error}", source_path.display()))?;
    let opened_meta = source_file
        .metadata()
        .map_err(|error| format!("stat release executable {}: {error}", source_path.display()))?;
    if !opened_meta.is_file() {
        return Err(format!(
            "release executable {} is not a regular file",
            source_path.display()
        ));
    }
    if opened_meta.len() == 0 || opened_meta.len() > MAX_APP_ARTIFACT_BYTES {
        return Err(format!(
            "release executable {} size ({} bytes) is out of bounds",
            source_path.display(),
            opened_meta.len()
        ));
    }

    let app_artifacts_dir = artifacts_root.join(app_id);
    ensure_private_directory_chain(artifacts_root, &app_artifacts_dir)?;
    let dest_path = app_artifacts_dir.join(binary);
    let mut temp_file = tempfile::Builder::new()
        .prefix(".seeddesk-artifact-")
        .tempfile_in(&app_artifacts_dir)
        .map_err(|error| format!("stage release executable for {app_id}: {error}"))?;
    let mut copied: u64 = 0;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = source_file.read(&mut buffer).map_err(|error| {
            format!("read release executable {}: {error}", source_path.display())
        })?;
        if count == 0 {
            break;
        }
        copied = copied.saturating_add(count as u64);
        if copied > MAX_APP_ARTIFACT_BYTES {
            return Err(format!(
                "release executable {} exceeds {MAX_APP_ARTIFACT_BYTES} bytes",
                source_path.display()
            ));
        }
        temp_file
            .write_all(&buffer[..count])
            .map_err(|error| format!("write staged executable for {app_id}: {error}"))?;
    }
    temp_file
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("chmod staged executable for {app_id}: {error}"))?;
    temp_file
        .as_file()
        .sync_all()
        .map_err(|error| format!("sync staged executable for {app_id}: {error}"))?;
    temp_file.persist(&dest_path).map_err(|error| {
        format!(
            "persist release executable {}: {}",
            dest_path.display(),
            error.error
        )
    })?;
    Ok(dest_path)
}

#[allow(clippy::too_many_arguments)]
fn verify_payload(
    program_canonical: &Path,
    copied_binary: &Path,
    app: &ValidatedExternalApp,
    commit: &str,
    stop: &seeddesk_wait::Flag,
    options: ExternalBuildOptions,
    build_log: &mut BuildLog,
) -> Result<Result<(), ExternalFailure>, String> {
    // 1. Open the copied payload once (O_NOFOLLOW) and verify its static ELF
    // build-id slot before executing anything, then pass the exact same open
    // descriptor to the confined zero-network, zero-write ToolSandbox probe.
    let binary_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(copied_binary)
        .map_err(|error| format!("open stamped payload {}: {error}", copied_binary.display()))?;
    let stamped = match stamped_build_id_of(&binary_file) {
        Ok(id) => id,
        Err(error) => {
            return Ok(Err(ExternalFailure::new(
                "Its payload is not one SeedDesk can install",
                Some(format!("cannot read stamped ELF build identity: {error}")),
            )));
        }
    };
    if stamped.as_deref() != Some(commit) {
        return Ok(Err(ExternalFailure::new(
            "Its payload is not one SeedDesk can install",
            Some(format!(
                "stamped ELF build identity {stamped:?} does not match commit {commit:?}"
            )),
        )));
    }

    let mut probe_sandbox = ToolSandbox::new("/usr/bin/env");
    let inside_path = probe_sandbox
        .input(&binary_file, &app.binary)
        .map_err(|error| format!("attach stamped payload to ToolSandbox: {error}"))?;
    probe_sandbox
        .arg("--")
        .arg(&inside_path)
        .arg("--seeddesk-build-id")
        .scratch_limit(PROBE_SCRATCH_TMPFS_BYTES)
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .limit(Resource::CoreDump, 0)
        .limit(Resource::FileSize, 0)
        .limit(Resource::Cpu, options.probe_timeout.as_secs().max(1));

    let mut probe_cmd = probe_sandbox
        .command()
        .map_err(|error| format!("build confined build-id probe sandbox: {error}"))?;
    let probe_out = run_supervised_command(
        &mut probe_cmd,
        None,
        stop,
        options.probe_timeout,
        MAX_PROBE_STDOUT_BYTES + 1,
        MAX_PROBE_STDERR_BYTES,
    )?;
    if probe_out.stopped {
        return Err("the build was stopped".to_owned());
    }
    if probe_out.timed_out {
        return Ok(Err(ExternalFailure::new(
            "Its payload is not one SeedDesk can install",
            Some("confined --seeddesk-build-id startup probe timed out".to_owned()),
        )));
    }
    if probe_out.exit_code != Some(0) {
        let stderr = String::from_utf8_lossy(&probe_out.stderr);
        build_log.block("build-id-probe-stderr", stderr.as_bytes());
        return Ok(Err(ExternalFailure::new(
            "Its payload is not one SeedDesk can install",
            Some(format!(
                "confined --seeddesk-build-id probe exited with {:?}: {}",
                probe_out.exit_code,
                stderr.trim()
            )),
        )));
    }
    if probe_out.stdout_truncated || probe_out.stdout.len() > MAX_PROBE_STDOUT_BYTES {
        return Ok(Err(ExternalFailure::new(
            "Its payload is not one SeedDesk can install",
            Some(format!(
                "confined --seeddesk-build-id probe wrote more than {MAX_PROBE_STDOUT_BYTES} bytes"
            )),
        )));
    }
    let reported = String::from_utf8_lossy(&probe_out.stdout).trim().to_owned();
    if reported != commit {
        return Ok(Err(ExternalFailure::new(
            "Its payload is not one SeedDesk can install",
            Some(format!(
                "confined --seeddesk-build-id probe answered {reported:?}, expected {commit:?}"
            )),
        )));
    }

    // 3. When the app draws a window, verify the `.seeddesk_frame_stalls` ELF mark.
    if !app.noninteractive && !app.unlisted {
        const CHECK_FRAME_STALLS_SCRIPT: &str = r#"
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import test_job_apps
ok = test_job_apps.records_frame_stalls(Path(sys.argv[2]))
sys.exit(0 if ok else 2)
"#;
        let mut stall_cmd = minimal_python_command(&[
            OsString::from("-I"),
            OsString::from("-B"),
            OsString::from("-c"),
            OsString::from(CHECK_FRAME_STALLS_SCRIPT),
            program_canonical.join("scripts").into_os_string(),
            copied_binary.as_os_str().to_owned(),
        ]);
        let stall_out = run_supervised_command(
            &mut stall_cmd,
            None,
            stop,
            options.host_helper_timeout,
            16 * 1024,
            16 * 1024,
        )?;
        if stall_out.stopped {
            return Err("the build was stopped".to_owned());
        }
        if stall_out.timed_out || stall_out.exit_code != Some(0) {
            let stderr = String::from_utf8_lossy(&stall_out.stderr);
            return Ok(Err(ExternalFailure::new(
                "Its payload is not one SeedDesk can install",
                Some(if stderr.trim().is_empty() {
                    "windowed app release payload does not carry SeedDesk's frame-stall recording mark (.seeddesk_frame_stalls)".to_owned()
                } else {
                    stderr.trim().to_owned()
                }),
            )));
        }
    }

    Ok(Ok(()))
}

#[allow(clippy::too_many_arguments)]
fn write_external_catalog(
    program_canonical: &Path,
    clone_canonical: &Path,
    host_input_path: &Path,
    commit: &str,
    catalog_path: &Path,
    passed_app_ids: &[String],
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    build_log: &mut BuildLog,
) -> Result<Result<(), String>, String> {
    let script = format!(
        r#"
import os, stat, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import app_catalog
{PYTHON_READ_EXTERNAL_APP_HELPER}
program_root = Path(sys.argv[2])
clone_root = Path(sys.argv[3])
commit = sys.argv[4]
catalog_path = Path(sys.argv[5])
apps = tuple(_read_external_app(app_catalog, clone_root / app_id) for app_id in sys.argv[6:])
app_catalog.write_repository_catalog(catalog_path, apps, commit, root=program_root)
"#
    );
    let mut args = vec![
        OsString::from("-I"),
        OsString::from("-B"),
        OsString::from("-c"),
        OsString::from(script),
        program_canonical.join("scripts").into_os_string(),
        program_canonical.as_os_str().to_owned(),
        clone_canonical.as_os_str().to_owned(),
        OsString::from(commit),
        catalog_path.as_os_str().to_owned(),
    ];
    for app_id in passed_app_ids {
        args.push(OsString::from(app_id));
    }
    let mut command = minimal_python_command(&args);
    command.env(host_input::ENVIRONMENT, host_input_path);

    let output = run_supervised_command(&mut command, None, stop, timeout, 64 * 1024, 64 * 1024)?;
    if output.stopped {
        return Err("the build was stopped".to_owned());
    }
    let combined = combine_output(&output.stdout, &output.stderr);
    if !combined.is_empty() {
        build_log.block("write-catalog", &combined);
    }
    if output.timed_out {
        return Ok(Err("writing repository catalog timed out".to_owned()));
    }
    if output.exit_code != Some(0) {
        return Ok(Err(String::from_utf8_lossy(&combined).trim().to_owned()));
    }
    Ok(Ok(()))
}

fn compute_build_inputs(
    repository: &str,
    app_id: &str,
    seeddesk: &str,
    commit: &str,
    binary: &Path,
) -> Result<String, String> {
    let binary_sha = sha256_file(binary)?;
    let mut hasher = Sha256::new();
    hasher.update(b"seeddesk-external-app-build-v1\0");
    hasher.update(repository.as_bytes());
    hasher.update(b"\0");
    hasher.update(app_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(seeddesk.as_bytes());
    hasher.update(b"\0");
    hasher.update(commit.as_bytes());
    hasher.update(b"\0");
    hasher.update(binary_sha.as_bytes());
    Ok(hex_lower(&hasher.finalize()))
}

#[derive(Serialize)]
struct ExternalResultDocument {
    schema: u32,
    repository: String,
    seeddesk: String,
    commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    applications: Option<BTreeMap<String, ExternalAppResult>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<ExternalFailure>,
}

#[derive(Serialize)]
struct ExternalAppResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    executable: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build_inputs: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<ExternalFailure>,
}

impl ExternalAppResult {
    fn built(executable: PathBuf, build_inputs: String) -> Self {
        Self {
            executable: Some(executable),
            build_inputs: Some(build_inputs),
            failed: None,
        }
    }

    fn failed(message: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            executable: None,
            build_inputs: None,
            failed: Some(ExternalFailure::new(message, detail)),
        }
    }
}

#[derive(Serialize)]
pub(super) struct ExternalFailure {
    pub(super) message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) detail: Option<String>,
}

impl ExternalFailure {
    fn new(message: impl Into<String>, detail: Option<String>) -> Self {
        let detail = detail.and_then(|text| {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        Self {
            message: message.into(),
            detail,
        }
    }
}

fn write_repository_failure(
    request: &Request<'_>,
    seeddesk: &str,
    commit: Option<&str>,
    message: &str,
    detail: Option<String>,
) -> Result<(), String> {
    let document = ExternalResultDocument {
        schema: RESULT_SCHEMA,
        repository: request.repository.as_str().to_owned(),
        seeddesk: seeddesk.to_owned(),
        commit: commit.map(str::to_owned),
        catalog: None,
        applications: None,
        failed: Some(ExternalFailure::new(message, detail)),
    };
    write_result_document(request.output, &document)
}

fn write_apps_result(
    request: &Request<'_>,
    seeddesk: &str,
    commit: &str,
    applications: BTreeMap<String, ExternalAppResult>,
    catalog: Option<PathBuf>,
) -> Result<(), String> {
    let document = ExternalResultDocument {
        schema: RESULT_SCHEMA,
        repository: request.repository.as_str().to_owned(),
        seeddesk: seeddesk.to_owned(),
        commit: Some(commit.to_owned()),
        catalog,
        applications: Some(applications),
        failed: None,
    };
    write_result_document(request.output, &document)
}

fn write_result_document(output: &Path, document: &ExternalResultDocument) -> Result<(), String> {
    fs::create_dir_all(output)
        .map_err(|error| format!("make output directory {}: {error}", output.display()))?;
    let mut bytes = serde_json::to_vec_pretty(document)
        .map_err(|error| format!("serialize result document: {error}"))?;
    bytes.push(b'\n');
    let result_path = output.join(RESULT_FILE);
    seeddesk_atomic_file::write(&result_path, bytes)
        .map_err(|error| format!("write {}: {error}", result_path.display()))
}

fn select_pinned_toolchain_dir(program_canonical: &Path) -> Result<PathBuf, String> {
    let channel = read_toml_string_key(&program_canonical.join("rust-toolchain.toml"), "channel")
        .ok_or_else(|| {
        format!(
            "cannot read pinned Rust toolchain channel from {}",
            program_canonical.join("rust-toolchain.toml").display()
        )
    })?;

    if let Some(root) = std::env::var_os("SEEDDESK_MERGE_TOOLCHAIN_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    {
        if is_valid_toolchain_dir(&root) {
            return fs::canonicalize(&root)
                .map_err(|error| format!("resolve toolchain {}: {error}", root.display()));
        }
    }

    let mut search_roots = Vec::new();
    if let Ok(home) = agent_home_directory() {
        if let Ok(inputs) = rust_inputs_following_checkout(&home) {
            for path in inputs {
                if path.file_name().is_some_and(|name| name == "toolchains") && path.is_dir() {
                    search_roots.push(path);
                }
            }
        }
        let default_toolchains = home.join(".rustup/toolchains");
        if default_toolchains.is_dir() && !search_roots.contains(&default_toolchains) {
            search_roots.push(default_toolchains);
        }
    }
    if let Some(rustup_home) = std::env::var_os("RUSTUP_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    {
        let toolchains = rustup_home.join("toolchains");
        if toolchains.is_dir() && !search_roots.contains(&toolchains) {
            search_roots.push(toolchains);
        }
    }

    let prefix = format!("{channel}-");
    for toolchains_dir in search_roots {
        let Ok(entries) = fs::read_dir(&toolchains_dir) else {
            continue;
        };
        let mut installed: Vec<(String, PathBuf)> = entries
            .flatten()
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    entry.path(),
                )
            })
            .filter(|(_, path)| is_valid_toolchain_dir(path))
            .collect();
        installed.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, path)) = installed
            .iter()
            .find(|(name, _)| name == &channel || name.starts_with(&prefix))
        {
            return fs::canonicalize(path)
                .map_err(|error| format!("resolve pinned toolchain {}: {error}", path.display()));
        }
    }

    Err(format!(
        "pinned Rust toolchain {channel:?} from rust-toolchain.toml is not installed on this host"
    ))
}

fn is_valid_toolchain_dir(dir: &Path) -> bool {
    dir.is_dir()
        && fs::metadata(dir.join("bin/cargo"))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        && fs::metadata(dir.join("bin/rustc"))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn read_toml_string_key(path: &Path, key: &str) -> Option<String> {
    let manifest = fs::read_to_string(path).ok()?;
    for line in manifest.lines() {
        if let Some(value) = line
            .trim()
            .strip_prefix(key)
            .and_then(|rest| rest.trim().strip_prefix('='))
        {
            let cleaned = value.trim().trim_matches('"');
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn verify_program_scripts(program_canonical: &Path) -> Result<(), String> {
    for relative in [
        "scripts/app_location.py",
        "scripts/app_catalog.py",
        "scripts/app_api.py",
        "scripts/dependency_security.py",
        "scripts/third_party_notices.py",
        "scripts/build_identity.py",
        "scripts/test_job_apps.py",
        "rust-toolchain.toml",
    ] {
        let path = program_canonical.join(relative);
        let meta = fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "canonical SeedDesk program is missing {}: {error}",
                path.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "canonical SeedDesk program file {} must be a regular file",
                path.display()
            ));
        }
    }
    Ok(())
}

fn require_executable_file(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::metadata(path)
        .map_err(|error| format!("inspect required {label} at {}: {error}", path.display()))?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err(format!(
            "{label} at {} is not a regular executable file",
            path.display()
        ));
    }
    Ok(())
}

fn verify_real_directory(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("inspect {label} {}: {error}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "{label} {} is not a real directory",
            path.display()
        ));
    }
    Ok(())
}

/// Ensure `target` exists inside `base` with `0o700` permissions and zero
/// symlinks in any component between `base` and `target`.
fn ensure_private_directory_chain(base: &Path, target: &Path) -> Result<(), String> {
    let rel = target.strip_prefix(base).map_err(|_| {
        format!(
            "directory {} lies outside {}",
            target.display(),
            base.display()
        )
    })?;
    let mut current = base.to_path_buf();
    for component in rel.components() {
        let Component::Normal(part) = component else {
            return Err(format!(
                "directory {} has non-normal path component",
                target.display()
            ));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(format!(
                        "path {} must be a real directory, not a symbolic link",
                        current.display()
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                DirBuilder::new()
                    .mode(0o700)
                    .create(&current)
                    .map_err(|err| format!("create directory {}: {err}", current.display()))?;
            }
            Err(error) => {
                return Err(format!("inspect directory {}: {error}", current.display()));
            }
        }
    }
    Ok(())
}

fn create_dir_all_private(path: &Path) -> Result<(), String> {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(path)
        .map_err(|error| format!("create private directory {}: {error}", path.display()))
}

fn bwrap_launcher_command() -> Command {
    if Path::new(USER_NAMESPACE_EXEC).is_file() {
        // The namespace entry runs the program it is given, as is.
        let mut command = Command::new(USER_NAMESPACE_EXEC);
        command.arg(BUBBLEWRAP);
        command
    } else {
        Command::new(BUBBLEWRAP)
    }
}

fn cargo_mask_arguments(clone_root: &Path, masks: &CargoMasks) -> Vec<OsString> {
    let mut arguments = Vec::with_capacity(masks.directories.len() * 4 + masks.files.len() * 3);
    for rel in &masks.directories {
        let mount_point = clone_root.join(rel);
        arguments.extend([
            OsString::from("--tmpfs"),
            mount_point.as_os_str().to_owned(),
            OsString::from("--remount-ro"),
            mount_point.into_os_string(),
        ]);
    }
    for rel in &masks.files {
        let mount_point = clone_root.join(rel);
        arguments.extend([
            OsString::from("--ro-bind"),
            OsString::from("/dev/null"),
            mount_point.into_os_string(),
        ]);
    }
    arguments
}

fn minimal_python_command(args: &[OsString]) -> Command {
    let mut command = Command::new(PYTHON3);
    command
        .env_clear()
        .env("PATH", MINIMAL_HOST_PATH)
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("TMPDIR", "/tmp")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(args);
    command
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| format!("open {} for hashing: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| format!("read {} for hashing: {error}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn combine_output(stdout: &[u8], stderr: &[u8]) -> Vec<u8> {
    let mut combined = Vec::with_capacity(stdout.len() + stderr.len() + 1);
    combined.extend_from_slice(stdout);
    if !stdout.is_empty() && !stdout.ends_with(b"\n") && !stderr.is_empty() {
        combined.push(b'\n');
    }
    combined.extend_from_slice(stderr);
    combined
}

fn bounded_tail(bytes: &[u8]) -> Option<String> {
    let slice = if bytes.len() > MAX_FAILURE_DETAIL_BYTES {
        let start = bytes.len() - MAX_FAILURE_DETAIL_BYTES;
        let tail = &bytes[start..];
        match tail.iter().position(|&b| b == b'\n') {
            Some(pos) if pos + 1 < tail.len() => &tail[pos + 1..],
            _ => tail,
        }
    } else {
        bytes
    };
    let text = String::from_utf8_lossy(slice);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) struct BuildLog {
    file: File,
}

impl BuildLog {
    pub(super) fn create(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create log directory {}: {error}", parent.display()))?;
        }
        // atomic-write: exempt a live log the build writes as it goes, read only
        // by a person looking at what a build said.
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|error| format!("open build log {}: {error}", path.display()))?;
        Ok(Self { file })
    }

    fn line(&mut self, line: &str) {
        let _ = writeln!(self.file, "{line}");
    }

    fn block(&mut self, label: &str, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let _ = writeln!(self.file, "--- {label} ---");
        let _ = self.file.write_all(bytes);
        if !bytes.ends_with(b"\n") {
            let _ = writeln!(self.file);
        }
    }
}

struct SupervisedProcessGroup {
    child: Option<Child>,
    pid: libc::pid_t,
}

impl SupervisedProcessGroup {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        command.process_group(0);
        let child = spawn_supervised_sandbox_child(command)?;
        let pid = libc::pid_t::try_from(child.id()).unwrap_or(0);
        Ok(Self {
            child: Some(child),
            pid,
        })
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            if self.pid > 0 {
                // SAFETY: `-self.pid` targets only the child's dedicated process
                // group created by `process_group(0)` prior to reaping.
                let _ = unsafe { libc::kill(-self.pid, libc::SIGKILL) };
            }
            let _ = child.kill();
            let _ = child.wait();
            forget_supervised_sandbox_child(self.pid);
        }
    }

    fn wait_finished(&mut self) -> io::Result<std::process::ExitStatus> {
        let mut child = self
            .child
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "process already reaped"))?;
        let status = child.wait();
        forget_supervised_sandbox_child(self.pid);
        status
    }
}

impl Drop for SupervisedProcessGroup {
    fn drop(&mut self) {
        self.terminate();
    }
}

struct CommandOutcome {
    exit_code: Option<i32>,
    timed_out: bool,
    stopped: bool,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
}

fn run_supervised_command(
    command: &mut Command,
    stdin_bytes: Option<&[u8]>,
    stop: &seeddesk_wait::Flag,
    timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
) -> Result<CommandOutcome, String> {
    if stop.is_raised() {
        return Ok(CommandOutcome {
            exit_code: None,
            timed_out: false,
            stopped: true,
            stdout: Vec::new(),
            stdout_truncated: false,
            stderr: Vec::new(),
        });
    }

    command
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut guard = SupervisedProcessGroup::spawn(command)
        .map_err(|error| format!("start build subprocess: {error}"))?;
    let child = guard.child.as_mut().expect("child spawned");

    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
    }

    let mut stdout_fd = Some(OwnedFd::from(child.stdout.take().expect("stdout piped")));
    let mut stderr_fd = Some(OwnedFd::from(child.stderr.take().expect("stderr piped")));
    if let Some(fd) = &stdout_fd {
        set_nonblocking(fd).map_err(|error| format!("configure stdout pipe: {error}"))?;
    }
    if let Some(fd) = &stderr_fd {
        set_nonblocking(fd).map_err(|error| format!("configure stderr pipe: {error}"))?;
    }

    let bound = EXTERNAL_STEP_WATCHDOG.within(timeout);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut stdout_truncated = false;
    let mut chunk = [0_u8; 8192];

    while stdout_fd.is_some() || stderr_fd.is_some() {
        let mut polled = Vec::with_capacity(3);
        let mut kinds = Vec::with_capacity(3);
        polled.push((stop.as_fd(), Interest::Readable));
        kinds.push(0_u8);
        if let Some(fd) = &stdout_fd {
            polled.push((fd.as_fd(), Interest::Readable));
            kinds.push(1_u8);
        }
        if let Some(fd) = &stderr_fd {
            polled.push((fd.as_fd(), Interest::Readable));
            kinds.push(2_u8);
        }

        let Some(ready_index) = seeddesk_wait::first_ready(&polled, &bound)
            .map_err(|error| format!("wait on build subprocess output: {error}"))?
        else {
            guard.terminate();
            return Ok(CommandOutcome {
                exit_code: None,
                timed_out: true,
                stopped: false,
                stdout,
                stdout_truncated,
                stderr,
            });
        };

        let kind = kinds[ready_index];
        if kind == 0 {
            guard.terminate();
            return Ok(CommandOutcome {
                exit_code: None,
                timed_out: false,
                stopped: true,
                stdout,
                stdout_truncated,
                stderr,
            });
        }

        let is_stdout = kind == 1;
        let target_fd = if is_stdout {
            stdout_fd.as_ref().expect("stdout open")
        } else {
            stderr_fd.as_ref().expect("stderr open")
        };

        loop {
            match read_nonblocking_fd(target_fd, &mut chunk) {
                Ok(0) => {
                    if is_stdout {
                        stdout_fd = None;
                    } else {
                        stderr_fd = None;
                    }
                    break;
                }
                Ok(count) => {
                    if is_stdout {
                        let remaining = max_stdout_bytes.saturating_sub(stdout.len());
                        if remaining >= count {
                            stdout.extend_from_slice(&chunk[..count]);
                        } else {
                            if remaining > 0 {
                                stdout.extend_from_slice(&chunk[..remaining]);
                            }
                            stdout_truncated = true;
                        }
                    } else {
                        let remaining = max_stderr_bytes.saturating_sub(stderr.len());
                        if remaining >= count {
                            stderr.extend_from_slice(&chunk[..count]);
                        } else if remaining > 0 {
                            stderr.extend_from_slice(&chunk[..remaining]);
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(format!("read build subprocess output: {error}")),
            }
        }
    }

    let child = guard.child.as_ref().expect("child still owned");
    let process = seeddesk_wait::Process::of_child(child)
        .map_err(|error| format!("watch build subprocess exit: {error}"))?;
    let waited = [
        (stop.as_fd(), Interest::Readable),
        (process.as_fd(), Interest::Readable),
    ];
    match seeddesk_wait::first_ready(&waited, &bound)
        .map_err(|error| format!("wait for build subprocess exit: {error}"))?
    {
        None => {
            guard.terminate();
            return Ok(CommandOutcome {
                exit_code: None,
                timed_out: true,
                stopped: false,
                stdout,
                stdout_truncated,
                stderr,
            });
        }
        Some(0) => {
            guard.terminate();
            return Ok(CommandOutcome {
                exit_code: None,
                timed_out: false,
                stopped: true,
                stdout,
                stdout_truncated,
                stderr,
            });
        }
        Some(_) => {}
    }

    let status = guard
        .wait_finished()
        .map_err(|error| format!("reap build subprocess: {error}"))?;
    Ok(CommandOutcome {
        exit_code: status.code(),
        timed_out: false,
        stopped: false,
        stdout,
        stdout_truncated,
        stderr,
    })
}

fn set_nonblocking(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: `fd` is a valid pipe descriptor owned by this process.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_nonblocking_fd(fd: &OwnedFd, buffer: &mut [u8]) -> io::Result<usize> {
    // SAFETY: `fd` is valid and `buffer` is a valid writable slice.
    let count = unsafe {
        libc::read(
            fd.as_raw_fd(),
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            buffer.len(),
        )
    };
    if count < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(count as usize)
    }
}

//! The sandbox a build of a repository's apps runs in.
//!
//! It is the merge manager's validation sandbox
//! (`crates/seeddesk-merge-manager/src/sandbox.rs`) for a different checkout:
//! the whole host read-only, private `/tmp` and `/run`, the network, and the
//! host's cgroup namespace so the Test Worker Pool can give each job a group
//! of its own below the background group. The home directory is replaced by
//! an empty one holding only the Rust toolchain and Cargo's caches, read-only,
//! and SeedDesk's shared state, every chat's worktree and the merge manager's
//! integration are hidden. What the build may read back is the repository's
//! clone, read-only, and the common Git directory, read-only; what it may
//! write is the builder's own checkout, whose `app-repositories/` is the
//! build's own ([`bind_checkout`]), and the stores every gate shares: the
//! proof store, the runtime component store, the pool, the compiler cache and
//! the public dependency records. The scheduler's public directory is shown
//! read-only, as to a chat's gate: a build that cannot read the installed
//! selection there takes the legacy path, which the scheduler has fenced off.
//!
//! A repository's jobs run in the scheduler's workers, on the scheduler's own copy
//! of the checkout's commit. What they make comes back into the builder's checkout
//! only below `target/` (the payloads the scheduler exports) and `.artifacts/` (the
//! job logs this build keeps), and this code reads it there as data. What this
//! sandbox runs never comes from the checkout all the same: every tracked top-level
//! entry is shown from the immutable copy of its commit ([`bind_checkout`]), and
//! Python loads no bytecode it did not compile itself.

use super::{BuilderPaths, Request, Runner, NEW_COMMIT_ENV};
use crate::{
    delegated_test_worker_group, ensure_component_store, ensure_proof_store,
    ensure_tree_check_cache, forget_supervised_sandbox_child, spawn_supervised_sandbox_child,
};
use anyhow::{bail, Context, Result};
use seeddesk_asset_repositories::{host_input, Locations};
use seeddesk_core::{
    gate_history::{COMPONENT_STORE_ENV, PROOF_STORE_ENV, TREE_CHECK_CACHE_ENV},
    repository_apps::REPOSITORIES_DIRECTORY,
    sandbox::resolver_binding,
};
use seeddesk_workflow::gate_slots::{SHARED_STATE_ENV, TEST_WORKER_CGROUP_ENV};
use std::{
    env,
    ffi::OsString,
    fs,
    os::{
        fd::AsFd,
        unix::{
            fs::{FileTypeExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const BWRAP: &str = "/usr/bin/bwrap";

/// The build script, run from the builder's checkout.
const BUILD_SCRIPT: &str = "scripts/asset_repository_build.py";

/// Must match HOST_UNAVAILABLE_STATUS in scripts/test_job_gate.py.
const HOST_UNAVAILABLE_STATUS: i32 = 78;

/// Where the job gate emits its trace events (`DIRECTORY_ENV` in
/// `scripts/job_trace.py`).
const PROGRESS_DIRECTORY_ENV: &str = "SEEDDESK_GATE_PROGRESS_DIRECTORY";

/// What bubblewrap's `--unshare-all` stands for, without its
/// `--unshare-cgroup-try` and with the network kept, as the merge manager's
/// validation asks for it (`UNSHARE_ALL_BUT_CGROUP` there).
const UNSHARE_ALL_BUT_CGROUP_AND_NETWORK: [&str; 4] = [
    "--unshare-user-try",
    "--unshare-ipc",
    "--unshare-pid",
    "--unshare-uts",
];

/// Runs the build script in the sandbox, until it ends or `stop`, or the
/// request's own `discard`, is raised.
pub struct Sandboxed<'a> {
    pub paths: &'a BuilderPaths,
    pub locations: &'a Locations,
    pub stop: &'a seeddesk_wait::Flag,
}

impl Runner for Sandboxed<'_> {
    fn run(&self, request: &Request<'_>) -> Result<(), String> {
        if request.trust.is_external() {
            return super::external::run_external_build(
                self.paths,
                self.locations,
                request,
                self.stop,
            );
        }
        let python = OsString::from("/usr/bin/python3");
        let arguments = [
            // No environment, no working directory on the import path, and no
            // bytecode from anywhere but a directory that does not exist.
            OsString::from("-I"),
            OsString::from("-B"),
            OsString::from("-X"),
            OsString::from("pycache_prefix=/run/seeddesk-no-bytecode"),
            request.worktree.join(BUILD_SCRIPT).into_os_string(),
            OsString::from("run"),
            OsString::from("--root"),
            request.worktree.as_os_str().to_owned(),
            OsString::from("--repository"),
            OsString::from(request.repository.as_str()),
            OsString::from("--output"),
            request.output.as_os_str().to_owned(),
        ];
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is required for a build".to_owned())?;
        let mut command = sandboxed_command(
            self.paths,
            self.locations,
            request,
            &home,
            &python,
            &arguments,
        )
        .map_err(|error| format!("{error:#}"))?;
        static ATTEMPT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let attempt_id = format!(
            "asset-build:{}:{}:{}",
            request.repository.as_str(),
            std::process::id(),
            ATTEMPT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        command.env(
            seeddesk_workflow::sdscheduler_ipc::ATTEMPT_ID_ENV,
            &attempt_id,
        );
        let sdscheduler_socket =
            seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&self.paths.shared_state());
        let outcome = run_until_stopped(
            &mut command,
            request.log,
            &[self.stop, request.discard],
            Some((request.progress, request.progressed)),
            None,
        );
        if self.stop.is_raised() || request.discard.is_raised() || outcome.is_err() {
            let _ = seeddesk_workflow::sdscheduler_ipc::cancel_matching_requests(
                &sdscheduler_socket,
                request.worktree,
                Some(&attempt_id),
                std::time::Duration::from_secs(2),
            );
        }
        match outcome? {
            0 => Ok(()),
            HOST_UNAVAILABLE_STATUS => Err(format!(
                "the host could not run the build's jobs; what it said is in {}",
                request.log.display()
            )),
            status => Err(format!(
                "the build ended with status {status} and no result; what it said is in {}",
                request.log.display()
            )),
        }
    }
}

/// Run `command` logging to `log` and return its exit status; raising any `stops` flag kills it and
/// the whole sandbox. When `progress` is set, invokes its callback whenever the watched directory
/// changes.
pub fn run_until_stopped(
    command: &mut Command,
    log: &Path,
    stops: &[&seeddesk_wait::Flag],
    progress: Option<(&Path, &dyn Fn())>,
    started: Option<&dyn Fn(u32) -> Result<(), String>>,
) -> Result<i32, String> {
    // atomic-write: exempt a live log the build writes as it goes, read only
    // by a person looking at what a build said.
    let output = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log)
        .map_err(|error| format!("open {}: {error}", log.display()))?;
    let errors = output
        .try_clone()
        .map_err(|error| format!("share {}: {error}", log.display()))?;
    command
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(errors)
        .process_group(0);
    // Watch before spawning so early changes are not missed.
    let changes = progress.and_then(|(directory, _)| seeddesk_wait::Changes::of(directory).ok());
    let mut child = spawn_supervised_sandbox_child(command)
        .map_err(|error| format!("start the build's sandbox: {error}"))?;
    let pid = libc::pid_t::try_from(child.id()).unwrap_or(0);
    if let Some(started) = started {
        if let Err(error) = started(child.id()) {
            let _ = child.kill();
            let _ = child.wait();
            forget_supervised_sandbox_child(pid);
            return Err(error);
        }
    }
    let ended = seeddesk_wait::Process::of_child(&child)
        .and_then(|process| loop {
            let mut waited = vec![(process.as_fd(), seeddesk_wait::Interest::Readable)];
            waited.extend(
                stops
                    .iter()
                    .map(|stop| (stop.as_fd(), seeddesk_wait::Interest::Readable)),
            );
            let changed = waited.len();
            if let Some(changes) = &changes {
                waited.push((changes.as_fd(), seeddesk_wait::Interest::Readable));
            }
            match seeddesk_wait::first_ready(&waited, &seeddesk_wait::Forever)? {
                Some(ready) if ready == changed => {
                    if let Some(changes) = &changes {
                        changes.forget()?;
                    }
                    if let Some((_, progressed)) = progress {
                        progressed();
                    }
                }
                ready => break Ok(ready),
            }
        })
        .map_err(|error| format!("wait for the build: {error}"));
    if !matches!(ended, Ok(Some(0))) {
        // Bubblewrap takes everything in the sandbox with it.
        let _ = child.kill();
    }
    let status = child.wait();
    forget_supervised_sandbox_child(pid);
    ended?;
    if stops.iter().any(|stop| stop.is_raised()) {
        return Err("the build was stopped".to_owned());
    }
    let status = status.map_err(|error| format!("wait for the build: {error}"))?;
    Ok(status.code().unwrap_or(128))
}

/// Sound only while repo code cannot write top-level worktree names: bwrap 0.9.0 follows symlinks
/// when creating bind-mount destinations.
pub(super) fn bind_checkout(command: &mut Command, worktree: &Path, program: &Path) -> Result<()> {
    command
        .arg("--bind")
        .arg(worktree)
        .arg(worktree)
        .arg("--tmpfs")
        .arg(worktree.join(REPOSITORIES_DIRECTORY));
    let mut entries = fs::read_dir(program)
        .with_context(|| format!("list the build's program {}", program.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    for entry in entries {
        let metadata = fs::symlink_metadata(&entry)?;
        if metadata.file_type().is_symlink() {
            bail!(
                "the build's program holds a link at its top level: {}",
                entry.display()
            );
        }
        let name = entry.file_name().context("a program entry has no name")?;
        command
            .arg("--ro-bind")
            .arg(&entry)
            .arg(worktree.join(name));
    }
    Ok(())
}

/// The sandboxed command running `program` with `arguments` for `request`,
/// with `home` the person's home directory, which it replaces.
pub fn sandboxed_command(
    paths: &BuilderPaths,
    locations: &Locations,
    request: &Request<'_>,
    home: &Path,
    program: &OsString,
    arguments: &[OsString],
) -> Result<Command> {
    if request.trust.is_external() {
        bail!(
            "external repository {} cannot run in the co-developed SDScheduler sandbox",
            request.repository
        );
    }
    crate::workspace::require_background_work_for_heavy_job("asset-repository build")?;
    let metadata = fs::metadata(BWRAP).context("inspect required /usr/bin/bwrap")?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        bail!("/usr/bin/bwrap is not a regular executable file");
    }
    let common = &paths.common;
    let proof_store = ensure_proof_store(common)?;
    let component_store = ensure_component_store(common)?;
    let tree_check_cache = ensure_tree_check_cache(common)?;
    let compiler_cache = seeddesk_core::sandbox::compiler_cache_directory(common)?;
    let dependency_records = crate::workspace::dependency_record_cache_directory()?;
    let shared_build_cache = crate::workspace::shared_build_cache_directory()?;
    let crate_standing_table = crate::workspace::crate_standing_table_directory()?;
    let test_worker_group = delegated_test_worker_group();
    if !home.is_absolute() || home == Path::new("/") {
        bail!("HOME must be an absolute path other than / for a build's sandbox");
    }
    for (path, label) in [
        (request.worktree, "the builder's checkout"),
        (request.clone, "the repository's clone"),
    ] {
        if !path.is_dir() {
            bail!("{label} {} is not a directory", path.display());
        }
    }
    if !request.clone.starts_with(locations.store()) {
        bail!(
            "{} is not a clone in the Asset Repositories store",
            request.clone.display()
        );
    }

    let mut command = seeddesk_core::sandbox::background_namespace_command(Path::new(BWRAP))
        .context("prepare the build's background resource control")?;
    command
        .args(["--die-with-parent", "--new-session"])
        .args(UNSHARE_ALL_BUT_CGROUP_AND_NETWORK)
        .args(["--ro-bind", "/", "/"])
        .args(["--dev", "/dev"])
        .args(["--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run"]);
    // Preserve enclosing Mutator's native Git pin in private /run without exposing the rest of
    // /run.
    command.args([
        "--ro-bind-try",
        "/run/seeddesk-native-git",
        "/run/seeddesk-native-git",
    ]);
    if let Some(resolver) = resolver_binding(Path::new("/etc/resolv.conf"))? {
        command
            .arg("--dir")
            .arg(resolver.parent)
            .arg("--ro-bind")
            .arg(resolver.source)
            .arg(resolver.destination);
    }
    command.arg("--tmpfs").arg(home);
    for directory in [home.join(".cargo"), home.join(".rustup")] {
        command.arg("--dir").arg(directory);
    }
    for path in [
        home.join(".cargo/bin"),
        home.join(".cargo/registry"),
        home.join(".cargo/git"),
        home.join(".rustup/toolchains"),
        home.join(".rustup/settings.toml"),
    ] {
        if path.exists() {
            command.arg("--ro-bind").arg(&path).arg(&path);
        }
    }
    command.arg("--ro-bind").arg(common).arg(common);
    // SeedDesk's shared state, every chat's worktree and the merge manager's
    // integration: none of it is the build's to read.
    for root in seeddesk_workflow::worktree_storage::artifacts::recorded_payload_roots(common)? {
        if root.is_dir() {
            command.arg("--tmpfs").arg(&root);
        }
    }
    // SDScheduler's Unix socket, read-only at its own path after every mask,
    // so the asset repository build submits per-app jobs through SDScheduler.
    let sdscheduler_socket =
        seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&paths.shared_state());
    let has_sdscheduler_socket = fs::symlink_metadata(&sdscheduler_socket)
        .is_ok_and(|metadata| metadata.file_type().is_socket());
    if has_sdscheduler_socket {
        command
            .arg("--ro-bind")
            .arg(&sdscheduler_socket)
            .arg(&sdscheduler_socket);
    }
    command
        .arg("--ro-bind")
        .arg(request.clone)
        .arg(request.clone);
    bind_checkout(&mut command, request.worktree, request.program)?;
    command
        .arg("--bind")
        .arg(request.output)
        .arg(request.output);
    command.arg("--ro-bind").arg(&proof_store).arg(&proof_store);
    for path in [
        &component_store,
        &tree_check_cache,
        &compiler_cache,
        &dependency_records,
        &shared_build_cache,
    ] {
        command.arg("--bind").arg(path).arg(path);
    }
    // Bind only the standing table file read-only, excluding its adjacent rebuild lock and dump.
    command
        .arg("--ro-bind")
        .arg(&crate_standing_table)
        .arg(&crate_standing_table);
    if let Some(group) = &test_worker_group {
        command.arg("--bind").arg(group).arg(group);
    }
    command.arg("--chdir").arg(request.worktree);

    let path = env::join_paths([
        home.join(".cargo/bin"),
        PathBuf::from("/usr/local/sbin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/sbin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/sbin"),
        PathBuf::from("/bin"),
    ])?;
    command
        .env_clear()
        .arg("--")
        .arg(program)
        .args(arguments)
        .current_dir(request.worktree)
        .env("HOME", home)
        .env("PATH", path)
        .env("TMPDIR", "/tmp")
        .env("LANG", "C.UTF-8")
        .env("SEEDDESK_PROJECT_ROOT", request.worktree)
        .env("CARGO_TARGET_DIR", request.worktree.join("target"))
        .env("SEEDDESK_ISOLATED_VALIDATION", "1")
        .env("SEEDDESK_COMPILER_CACHE", &compiler_cache)
        .env(PROGRESS_DIRECTORY_ENV, request.progress)
        .env(host_input::ENVIRONMENT, request.host_input)
        .env(SHARED_STATE_ENV, common.join("seeddesk"))
        .env(PROOF_STORE_ENV, &proof_store)
        .env(TREE_CHECK_CACHE_ENV, &tree_check_cache)
        .env(COMPONENT_STORE_ENV, &component_store)
        .env(seeddesk_workflow::sdscheduler_ipc::QUEUE_ENV, "main")
        .env(
            seeddesk_workflow::sdscheduler_ipc::PRIORITY_ENV,
            seeddesk_workflow::sdscheduler_ipc::format_priority(&[
                seeddesk_workflow::sdscheduler_ipc::APP_TIER_MUTATOR,
                if request.new_commit {
                    seeddesk_workflow::sdscheduler_ipc::TIER_MERGE_MANAGER
                } else {
                    seeddesk_workflow::sdscheduler_ipc::TIER_APP_REBUILD
                },
            ]),
        )
        .env(
            seeddesk_workflow::sdscheduler_ipc::REQUEST_KIND_ENV,
            "app_build",
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    if has_sdscheduler_socket {
        command.env(
            seeddesk_workflow::sdscheduler_ipc::SOCKET_ENV,
            &sdscheduler_socket,
        );
    }
    if request.new_commit {
        command.env(NEW_COMMIT_ENV, "1");
    }
    if let Some(group) = &test_worker_group {
        command.env(TEST_WORKER_CGROUP_ENV, group);
    }
    seeddesk_core::gate_priority::configure_background_work_priority(&mut command)
        .context("set the build's background priority")?;
    Ok(command)
}

use super::*;

/// Validation keeps the host cgroup namespace because bwrap --unshare-all hides the delegated
/// background cgroup and has no flag to opt back out.
pub(super) fn configure_bwrap_base(
    command: &mut Command,
    share_network: bool,
    host_devices: bool,
    keep_cgroup_namespace: bool,
) -> Result<()> {
    let resolver = resolver_binding(Path::new("/etc/resolv.conf"))?;
    command.args(["--die-with-parent", "--new-session"]);
    if keep_cgroup_namespace {
        command.args(UNSHARE_ALL_BUT_CGROUP);
    } else {
        command.arg("--unshare-all");
    }
    if share_network {
        command.arg("--share-net");
    }
    command.args(["--ro-bind", "/", "/"]);
    if host_devices {
        command.args(["--dev-bind", "/dev", "/dev"]);
    } else {
        command.args(["--dev", "/dev"]);
    }
    command.args(["--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run"]);
    if let Some(resolver) = resolver {
        command
            .arg("--dir")
            .arg(resolver.parent)
            .arg("--ro-bind")
            .arg(resolver.source)
            .arg(resolver.destination);
    }
    Ok(())
}

/// What bubblewrap's `--unshare-all` stands for (bwrap(1)), without its
/// `--unshare-cgroup-try`.
pub(super) const UNSHARE_ALL_BUT_CGROUP: [&str; 5] = [
    "--unshare-user-try",
    "--unshare-ipc",
    "--unshare-pid",
    "--unshare-net",
    "--unshare-uts",
];

/// Delegated background cgroup bound by every validation for its jobs; under test it defaults to
/// None unless set by the test so tests never bind the host's group, while judging delegation
/// identically.
pub(super) fn delegated_test_worker_group() -> Option<PathBuf> {
    #[cfg(not(test))]
    {
        seeddesk_workflow::gate_slots::delegated_test_worker_group()
    }
    #[cfg(test)]
    {
        TEST_BACKGROUND_WORK_GROUP
            .with(|group| group.borrow().clone())
            .filter(|group| seeddesk_workflow::gate_slots::test_worker_group_is_delegated(group))
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_BACKGROUND_WORK_GROUP: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static TEST_BACKGROUND_WORK_STATUS_PATH: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn background_work_status_path() -> Option<PathBuf> {
    #[cfg(not(test))]
    {
        seeddesk_core::resource_control::background_work_status_path()
    }
    #[cfg(test)]
    {
        TEST_BACKGROUND_WORK_STATUS_PATH.with(|path| path.borrow().clone())
    }
}

pub(super) fn require_background_work_for_heavy_job(job_description: &str) -> Result<()> {
    seeddesk_core::resource_control::require_background_work_for_heavy_job_at(
        background_work_status_path().as_deref(),
        job_description,
    )
}

pub(super) fn ensure_vm_acceptance_lock(paths: &ManagerPaths) -> Result<PathBuf> {
    ensure_shared_pool_file(paths, "vm-acceptance.lock", "VM acceptance lock")
}

/// The failure record this manager's authoritative gates append to.
pub(super) fn ensure_gate_history_record(paths: &ManagerPaths) -> Result<PathBuf> {
    ensure_shared_pool_file(
        paths,
        seeddesk_core::gate_history::RECORD_FILE_NAME,
        "authoritative gate failure record",
    )
}

/// The shared Test Job proof store (`<common>/seeddesk/proofs/`), created
/// before it is bound into a validation: a gate reads and writes it there, and
/// a missing store is an empty one, so creating it is always safe.
pub(super) fn ensure_proof_store(paths: &ManagerPaths) -> Result<PathBuf> {
    ensure_shared_store(
        paths,
        seeddesk_core::gate_history::PROOF_STORE_DIRECTORY_NAME,
        "Test Job proof store",
    )
}

/// Shared runtime component store (<common>/seeddesk/component-outputs/), created before binding:
/// validations keep passing component job outputs there and reuse outputs stored by any checkout
/// for the same job key.
pub(super) fn ensure_component_store(paths: &ManagerPaths) -> Result<PathBuf> {
    ensure_shared_store(
        paths,
        seeddesk_core::gate_history::COMPONENT_STORE_DIRECTORY_NAME,
        "runtime component store",
    )
}

/// The non-authoritative tree-check memo cache
/// (`<common>/seeddesk/tree-check-cache/`), bound writable into validation
/// sandboxes while `proofs/` stays strictly read-only.
pub(super) fn ensure_tree_check_cache(paths: &ManagerPaths) -> Result<PathBuf> {
    ensure_shared_store(
        paths,
        seeddesk_core::gate_history::TREE_CHECK_CACHE_DIRECTORY_NAME,
        "tree-check memo cache",
    )
}

pub(super) const SDSCHEDULER_SOCKET_ENV: &str = seeddesk_workflow::sdscheduler_ipc::SOCKET_ENV;

/// `SDScheduler`'s socket while one is bound there, `None` otherwise. Anything
/// but a Unix socket, a symlink to one included, is refused.
pub(super) fn sdscheduler_service_socket(paths: &ManagerPaths) -> Option<PathBuf> {
    let socket =
        seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&paths.shared_state_directory);
    fs::symlink_metadata(&socket)
        .is_ok_and(|metadata| metadata.file_type().is_socket())
        .then_some(socket)
}

fn ensure_shared_store(paths: &ManagerPaths, name: &str, description: &str) -> Result<PathBuf> {
    let directory = paths.git_common_directory.join("seeddesk");
    fs::create_dir_all(&directory).with_context(|| {
        format!(
            "create shared SeedDesk Git state directory {}",
            directory.display()
        )
    })?;
    require_owned_real_directory(&directory, "shared SeedDesk Git state directory")?;
    let store = directory.join(name);
    match fs::create_dir(&store) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("create the {description} {}", store.display()))
        }
    }
    require_owned_real_directory(&store, description)?;
    Ok(store)
}

/// Creates private (0700) `<shared state>/sdscheduler/<subdirectory>` if missing, refusing symlinks.
fn ensure_sdscheduler_subdirectory(
    paths: &ManagerPaths,
    subdirectory: &str,
    description: &str,
) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let state = seeddesk_workflow::sdscheduler_ipc::state_dir(&paths.shared_state_directory);
    let folder = state.join(subdirectory);
    fs::create_dir_all(&paths.shared_state_directory).with_context(|| {
        format!(
            "create the shared state directory {}",
            paths.shared_state_directory.display()
        )
    })?;
    match fs::create_dir(&state) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("create SDScheduler's state folder {}", state.display()))
        }
    }
    require_owned_real_directory(&state, "SDScheduler's state folder")?;
    match fs::DirBuilder::new().mode(0o700).create(&folder) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("create {description} {}", folder.display()))
        }
    }
    require_owned_real_directory(&folder, description)?;
    Ok(folder)
}

/// `SDScheduler`'s host-only admin folder, `<shared state>/sdscheduler/admin`,
/// made (0700) when it is missing, so a validation sandbox can hide it before
/// it starts: bubblewrap cannot put a tmpfs on a folder missing below its
/// read-only view, and one made after the start would show inside it.
/// `SDScheduler` takes the folder as it finds it, and every start binds its
/// admin socket there. A link at either level is refused.
pub(super) fn ensure_sdscheduler_admin_directory(paths: &ManagerPaths) -> Result<PathBuf> {
    ensure_sdscheduler_subdirectory(
        paths,
        seeddesk_workflow::sdscheduler_ipc::ADMIN_SUBDIRECTORY,
        "SDScheduler's admin folder",
    )
}

/// Hide the admin folder rather than the socket file because SDScheduler unlinks and rebinds the
/// socket on restart; do not bind over it later.
fn hide_sdscheduler_admin(command: &mut Command, paths: &ManagerPaths) -> Result<()> {
    let admin = ensure_sdscheduler_admin_directory(paths)?;
    command.arg("--tmpfs").arg(&admin);
    let effective =
        seeddesk_workflow::sdscheduler_ipc::admin_socket_path(&paths.shared_state_directory);
    if let Some(folder) = effective.parent() {
        // Like the manager's own state folders, never `/` and never a folder
        // holding the repository, which the sandbox must show.
        if folder != admin
            && folder != Path::new("/")
            && !paths.repository_root.starts_with(folder)
            && fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir())
        {
            command.arg("--tmpfs").arg(folder);
        }
    }
    Ok(())
}

/// True when `SDScheduler`'s main socket exists as a real Unix socket, but its
/// second name in `sdscheduler/sandbox/` is absent, not a real socket, or
/// refers to a different file (for example an older `SDScheduler` still
/// running, or a file system that refused hard links).
fn main_socket_lacks_sandbox_link(shared_state_directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let main_socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(shared_state_directory);
    let Ok(main_meta) = fs::symlink_metadata(&main_socket) else {
        return false;
    };
    if !main_meta.file_type().is_socket() {
        return false;
    }
    let sandbox_socket =
        seeddesk_workflow::sdscheduler_ipc::repo_sandbox_socket_path(shared_state_directory);
    match fs::symlink_metadata(&sandbox_socket) {
        Ok(sandbox_meta) if sandbox_meta.file_type().is_socket() => {
            main_meta.dev() != sandbox_meta.dev() || main_meta.ino() != sandbox_meta.ino()
        }
        _ => true,
    }
}

/// Show `SDScheduler`'s main socket to the validation sandbox by binding a
/// folder as `<shared>/sdscheduler`. A bind of the socket file onto the hidden
/// folder would stay on the old socket when SDScheduler starts again, because
/// nothing removes the file it lies on.
///
/// Normally `SDScheduler` keeps a hard link of its main socket alone in
/// `<shared>/sdscheduler/sandbox/`, so binding that folder exposes only the
/// socket and follows every later start. While a running `SDScheduler` has no
/// matching second name, show `<shared>/sdscheduler` read-only and mask its
/// admin folder behind a tmpfs.
fn show_sdscheduler_socket(command: &mut Command, paths: &ManagerPaths) -> Result<()> {
    let sandbox_dir = ensure_sdscheduler_subdirectory(
        paths,
        seeddesk_workflow::sdscheduler_ipc::SANDBOX_SUBDIRECTORY,
        "SDScheduler's sandbox socket folder",
    )?;
    let state_dir = seeddesk_workflow::sdscheduler_ipc::state_dir(&paths.shared_state_directory);
    if main_socket_lacks_sandbox_link(&paths.shared_state_directory) {
        command.arg("--ro-bind").arg(&state_dir).arg(&state_dir);
        hide_sdscheduler_admin(command, paths)?;
    } else {
        hide_sdscheduler_admin(command, paths)?;
        command.arg("--ro-bind").arg(&sandbox_dir).arg(&state_dir);
    }
    Ok(())
}

fn ensure_shared_pool_file(paths: &ManagerPaths, name: &str, description: &str) -> Result<PathBuf> {
    let directory = paths.git_common_directory.join("seeddesk");
    fs::create_dir_all(&directory).with_context(|| {
        format!(
            "create shared SeedDesk Git state directory {}",
            directory.display()
        )
    })?;
    require_owned_real_directory(&directory, "shared SeedDesk Git state directory")?;
    let path = directory.join(name);
    #[allow(clippy::disallowed_methods)]
    // host-open: opens read-write, which never waits on a pipe, and refuses anything but a regular file before any use
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("open exact {description} {}", path.display()))?;
    if !file.metadata()?.is_file() {
        bail!("{description} {} is not a regular file", path.display());
    }
    Ok(path)
}

pub(super) fn configure_validation_sandbox_filesystem(
    command: &mut Command,
    paths: &ManagerPaths,
    vm_acceptance_lock: Option<&Path>,
    proof_store: &Path,
    test_worker_group: Option<&Path>,
) -> Result<()> {
    let git_pointer = paths.scratch_worktree.join(".git");
    if !scratch_matches_manager_topology(paths)? {
        bail!(
            "manager scratch Git topology at {} is not the exact detached manager worktree",
            paths.scratch_worktree.display()
        );
    }
    let vm_paths = vm_acceptance_lock
        .map(|vm_acceptance_lock| {
            let vm_cache = require_real_subdirectory(
                &paths.repository_root,
                Path::new("tests/vm/cache"),
                "shared VM cache",
            )?;
            let scratch_vm_cache = require_real_subdirectory(
                &paths.scratch_worktree,
                Path::new("tests/vm/cache"),
                "scratch VM cache mount point",
            )?;
            if !vm_acceptance_lock.is_file() {
                bail!(
                    "VM acceptance lock {} is not a regular file",
                    vm_acceptance_lock.display()
                );
            }
            Ok((vm_cache, scratch_vm_cache))
        })
        .transpose()?;
    configure_bwrap_base(command, true, false, true)?;
    if vm_acceptance_lock.is_some() {
        match fs::symlink_metadata("/dev/kvm") {
            Ok(metadata) if metadata.file_type().is_char_device() => {
                command.args(["--dev-bind", "/dev/kvm", "/dev/kvm"]);
            }
            Ok(_) => bail!("/dev/kvm must be a real character device when present"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect /dev/kvm for validation sandbox"),
        }
    }
    configure_validation_home(command, paths)?;
    for root in seeddesk_workflow::worktree_storage::artifacts::recorded_payload_roots(
        &paths.git_common_directory,
    )? {
        if root.is_dir() && root != paths.shared_state_directory {
            command.arg("--tmpfs").arg(&root);
        }
    }
    if let Some(root) = paths.scratch_worktree.parent().filter(|p| {
        p.file_name()
            .is_some_and(|s| s == seeddesk_workflow::worktree_storage::artifacts::PRIVATE_DIRECTORY)
    }) {
        command.arg("--tmpfs").arg(root);
    }
    // Must come after binding / and the Git common directory; hides chat-store sockets (a ro-bind
    // still allows connecting) and re-binds only what the gate needs below.
    command.arg("--tmpfs").arg(&paths.shared_state_directory);
    show_sdscheduler_socket(command, paths)?;
    let hidden_directories = isolate_manager_state(command, paths);
    let gate_history_record = ensure_gate_history_record(paths)?;
    let tree_check_cache = ensure_tree_check_cache(paths)?;
    let compiler_cache =
        seeddesk_core::sandbox::compiler_cache_directory(&paths.git_common_directory)?;
    let dependency_records = dependency_record_cache_directory()?;
    let shared_build_cache = shared_build_cache_directory()?;
    let crate_standing_table = crate_standing_table_directory()?;
    command
        .arg("--bind")
        .arg(&paths.scratch_worktree)
        .arg(&paths.scratch_worktree)
        .arg("--ro-bind")
        .arg(&git_pointer)
        .arg(&git_pointer)
        // What this line of work has already failed. The tmpfs over the
        // manager's own state directory hides everything else beside it.
        .arg("--bind")
        .arg(&gate_history_record)
        .arg(&gate_history_record)
        // The shared proof store, strictly read-only: SDScheduler is the sole
        // authoritative writer on the host.
        .arg("--ro-bind")
        .arg(proof_store)
        .arg(proof_store)
        // Non-authoritative tree-check memo cache, writable outside proofs/.
        .arg("--bind")
        .arg(&tree_check_cache)
        .arg(&tree_check_cache);
    // The delegated background group, writable at its own path over the
    // read-only view of the cgroup tree: the Test Worker Pool gives each job
    // a child of it and reads from there what the job used.
    if let Some(group) = test_worker_group {
        command.arg("--bind").arg(group).arg(group);
    }
    if let (Some(vm_acceptance_lock), Some((vm_cache, scratch_vm_cache))) =
        (vm_acceptance_lock, vm_paths)
    {
        command
            .arg("--bind")
            .arg(&vm_cache)
            .arg(&scratch_vm_cache)
            .arg("--bind")
            .arg(vm_acceptance_lock)
            .arg(vm_acceptance_lock);
    }
    command.arg("--chdir").arg(&paths.scratch_worktree);
    append_manager_sandbox_masks(command, paths, &hidden_directories);
    // Must follow configure_validation_home's tmpfs over $HOME.
    command
        .arg("--bind")
        .arg(&dependency_records)
        .arg(&dependency_records)
        .arg("--bind")
        .arg(&shared_build_cache)
        .arg(&shared_build_cache)
        .arg("--ro-bind")
        .arg(&crate_standing_table)
        .arg(&crate_standing_table);
    command
        .arg("--bind")
        .arg(&compiler_cache)
        .arg(&compiler_cache)
        .arg("--setenv")
        .arg("SEEDDESK_COMPILER_CACHE")
        .arg(&compiler_cache);
    protect_account_runtime(command, true)?;
    Ok(())
}

pub(super) fn shared_build_cache_directory() -> Result<PathBuf> {
    #[cfg(test)]
    {
        // A test's HOME is its own; NSS still describes the host account,
        // whose store no test may write.
        let home = PathBuf::from(env::var_os("HOME").context("test home")?);
        seeddesk_core::sandbox::shared_build_cache_directory_in(&home)
    }
    #[cfg(not(test))]
    seeddesk_core::sandbox::shared_build_cache_directory()
}

pub(super) fn dependency_record_cache_directory() -> Result<PathBuf> {
    #[cfg(test)]
    {
        // As for the shared build cache: the host account's store, and its
        // earlier one below `/tmp`, are no test's to write.
        let home = PathBuf::from(env::var_os("HOME").context("test home")?);
        seeddesk_core::sandbox::dependency_record_cache_directory_in(&home)
    }
    #[cfg(not(test))]
    seeddesk_core::sandbox::dependency_record_cache_directory()
}

pub(super) fn crate_standing_table_directory() -> Result<PathBuf> {
    #[cfg(test)]
    {
        // As for the shared build cache: the host account's table is no
        // test's to create or bind.
        let home = PathBuf::from(env::var_os("HOME").context("test home")?);
        seeddesk_core::sandbox::crate_standing_table_directory_in(&home)
    }
    #[cfg(not(test))]
    seeddesk_core::sandbox::crate_standing_table_directory()
}

pub(super) fn configure_validation_home(command: &mut Command, paths: &ManagerPaths) -> Result<()> {
    let home =
        PathBuf::from(env::var_os("HOME").context("HOME is required for validation isolation")?);
    if !home.is_absolute() || home == Path::new("/") {
        bail!("HOME must be an absolute non-root path for validation isolation");
    }
    command.arg("--tmpfs").arg(&home);
    if paths.git_common_directory.starts_with(&home) {
        command
            .arg("--ro-bind")
            .arg(&paths.git_common_directory)
            .arg(&paths.git_common_directory);
    }
    command.arg("--dir").arg(home.join(".cargo"));
    for path in [home.join(".cargo/registry"), home.join(".cargo/git")] {
        if path.exists() {
            command.arg("--ro-bind").arg(&path).arg(&path);
        }
    }
    Ok(())
}

/// Hide control_directory rather than the socket file so a later manager rebinding the socket stays
/// hidden.
pub(super) fn isolate_manager_state(command: &mut Command, paths: &ManagerPaths) -> Vec<PathBuf> {
    let mut hidden = Vec::new();
    for directory in [&paths.state_directory, &paths.control_directory] {
        // A caller may explicitly place --state-dir above the repository. Do
        // not hide such a broad mount point; fall back to masking each file.
        if directory == Path::new("/") || paths.repository_root.starts_with(directory) {
            continue;
        }
        command.arg("--tmpfs").arg(directory);
        hidden.push(directory.clone());
    }
    hidden
}

pub(super) fn append_manager_sandbox_masks(
    command: &mut Command,
    paths: &ManagerPaths,
    hidden_directories: &[PathBuf],
) {
    let state_temporary = paths.state_path.with_extension("tmp");
    let event_temporary = paths.event_path.with_extension("tmp");
    for path in [
        &paths.socket_path,
        &paths.state_path,
        &state_temporary,
        &paths.event_path,
        &event_temporary,
        &paths.archive_path,
        &paths.lock_path,
        &paths.canonical_operation_lock_path,
    ] {
        if hidden_directories
            .iter()
            .any(|directory| path.starts_with(directory))
        {
            continue;
        }
        if fs::symlink_metadata(path).is_ok() {
            command.arg("--ro-bind").arg("/dev/null").arg(path);
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_ACCOUNT_RUNTIME: std::cell::RefCell<Option<seeddesk_core::locations::RuntimeLocations>> = const { std::cell::RefCell::new(None) };
}
pub(super) fn protect_account_runtime(command: &mut Command, performance: bool) -> Result<()> {
    #[cfg(test)]
    {
        // The fixture's HOME and socket directory are private to this test;
        // the host's NSS home and logind runtime remain outside the test.
        let home = PathBuf::from(env::var_os("HOME").context("test home")?);
        let layout = TEST_ACCOUNT_RUNTIME
            .with(|layout| layout.borrow().clone())
            .unwrap_or_else(|| {
                seeddesk_core::locations::RuntimeLocations::test_account(
                    unsafe { libc::geteuid() },
                    &home,
                )
            });
        seeddesk_core::runtime_trust::protect_sandbox(command, &layout, performance)
    }
    #[cfg(not(test))]
    seeddesk_core::runtime_trust::protect_account_sandbox(command, performance)
}

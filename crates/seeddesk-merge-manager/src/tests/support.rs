use super::*;

pub(super) const TEST_CANDIDATE_ID: &str =
    "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
pub(super) const TEST_ACTIVATION_TOKEN: &str = "550e8400-e29b-41d4-a716-446655440000";

#[track_caller]
pub(super) fn repository_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the package lies two directories below the repository")
}

#[track_caller]
pub(super) fn copy_plain_cargo_script_bundle(source: &Path, destination: &Path) {
    #[track_caller]
    fn copy_directory(source: &Path, destination: &Path, top_level: bool) {
        fs::create_dir_all(destination).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let path = entry.path();
            if name == OsStr::new("__pycache__")
                || matches!(
                    path.extension().and_then(OsStr::to_str),
                    Some("pyc" | "pyo")
                )
            {
                continue;
            }
            // Skip top-level entrypoints that trigger dependency-policy or app-catalog logic in the
            // real wrapper.
            if top_level
                && matches!(
                    name.to_str(),
                    Some(
                        "dependency_security.py"
                            | "dependency_security_attempt.py"
                            | "app_catalog.py"
                    )
                )
            {
                continue;
            }
            let output = destination.join(name);
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                copy_directory(&path, &output, false);
            } else {
                assert!(
                    kind.is_file(),
                    "script fixture source is not a regular file: {}",
                    path.display()
                );
                // Independent storage and the original executable permission
                // bits; new modules and their data travel with the bundle.
                fs::copy(&path, &output).unwrap();
            }
        }
    }
    copy_directory(source, destination, true);
}

/// The protected rustup selector list `scripts/cargo.sh` reads beside its
/// scripts, copied into a fixture checkout at `project`.
#[track_caller]
pub(super) fn copy_rustup_selector(project: &Path) {
    let list = Path::new("config/rustup-selector.json");
    fs::create_dir_all(project.join("config")).unwrap();
    fs::copy(repository_root().join(list), project.join(list)).unwrap();
}

#[track_caller]
pub(super) fn initialize_repository() -> (TempDir, String) {
    initialize_repository_at(TempDir::new().unwrap())
}

#[track_caller]
pub(super) fn initialize_repository_at(directory: TempDir) -> (TempDir, String) {
    git_success(
        directory.path(),
        ["init", "--quiet"],
        "initialize test Git repository",
    )
    .unwrap();
    seeddesk_atomic_file::write(directory.path().join(".git/info/exclude"), "target/\n").unwrap();
    git_success(
        directory.path(),
        ["config", "user.name", "SeedDesk Test"],
        "configure test Git name",
    )
    .unwrap();
    git_success(
        directory.path(),
        ["config", "user.email", "seeddesk-test@example.invalid"],
        "configure test Git email",
    )
    .unwrap();
    fs::create_dir_all(directory.path().join("src/bin")).unwrap();
    fs::create_dir_all(directory.path().join("crates/seeddesk-desktop/src")).unwrap();
    seeddesk_atomic_file::write(
        directory.path().join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() {}\n",
    )
    .unwrap();
    // The classifier asks what the processes a preview leaves standing are
    // built from, so a fixture repository has to have them.
    for (path, body) in [
        (".gitignore", "/target/\n"),
        (
            "src/bin/seeddesk.rs",
            "fn main() { seeddesk::compositor::run() }\n",
        ),
        ("src/bin/seeddeskctl.rs", "fn main() {}\n"),
        ("src/bin/seeddesk-merge-manager.rs", "fn main() {}\n"),
        ("src/lib.rs", "pub mod compositor;\npub mod notepad;\n"),
        ("src/compositor.rs", "// stable broker\n"),
        // Must not name a real crate module: the standing-binary closure analyzer scans this file's
        // literals.
        ("src/notepad.rs", "// application\n"),
        ("Cargo.toml", "[package]\nname = \"seeddesk\"\n"),
        ("Cargo.lock", "# lock\n"),
        ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.0\"\nprofile = \"minimal\"\ncomponents = [\"clippy\", \"rustfmt\", \"llvm-tools\"]\n"),
        ("build.rs", "fn main() {}\n"),
    ] {
        fs::create_dir_all(directory.path().join(path).parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(directory.path().join(path), body).unwrap();
    }
    git_success(directory.path(), ["add", "--all"], "stage test base").unwrap();
    git_success(
        directory.path(),
        ["commit", "--quiet", "-m", "base"],
        "commit test base",
    )
    .unwrap();
    let oid = git_stdout(directory.path(), ["rev-parse", "HEAD"]).unwrap();
    (directory, oid)
}

#[track_caller]
pub(super) fn write_executable_script(path: &Path, body: impl AsRef<[u8]>, mode: u32) {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).unwrap();
    }
    seeddesk_atomic_file::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[track_caller]
pub(super) fn git_as_test_author(directory: &Path, arguments: &[&str]) -> String {
    let mut all = vec![
        OsString::from("-c"),
        OsString::from("user.name=SeedDesk Test"),
        OsString::from("-c"),
        OsString::from("user.email=seeddesk-test@example.invalid"),
    ];
    all.extend(arguments.iter().map(OsString::from));
    let output = run_git_os(directory, all).unwrap();
    require_git_success(&output, &format!("git {}", arguments.join(" "))).unwrap();
    output.stdout.trim().to_owned()
}

#[track_caller]
pub(super) fn init_bare_repository(directory: &Path) {
    fs::create_dir_all(directory).unwrap();
    git_success(directory, ["init", "--bare", "--quiet"], "init bare remote").unwrap();
}

#[track_caller]
pub(super) fn init_empty_asset_clone(
    locations: &seeddesk_asset_repositories::Locations,
    name: &str,
) -> (seeddesk_asset_repositories::RepositoryName, PathBuf) {
    let name = seeddesk_asset_repositories::RepositoryName::parse(name).unwrap();
    let clone = locations.clone_directory(&name);
    fs::create_dir_all(&clone).unwrap();
    git_as_test_author(&clone, &["init", "-q", "-b", "main"]);
    git_as_test_author(&clone, &["commit", "-q", "--allow-empty", "-m", "apps"]);
    (name, clone)
}

#[track_caller]
pub(super) fn require_bwrap() {
    assert!(
        Path::new(BWRAP_PATH).is_file(),
        "the development tier requires Bubblewrap"
    );
}

pub(super) fn command_args(command: &Command) -> Vec<OsString> {
    command.get_args().map(OsStr::to_os_string).collect()
}

pub(super) fn command_env_entry<'a>(command: &'a Command, name: &str) -> Option<Option<&'a OsStr>> {
    command
        .get_envs()
        .find(|(key, _)| *key == OsStr::new(name))
        .map(|(_, value)| value)
}

pub(super) fn command_env_value<'a>(command: &'a Command, name: &str) -> Option<&'a OsStr> {
    command_env_entry(command, name).flatten()
}

pub(super) fn command_env_map(command: &Command) -> BTreeMap<String, Option<String>> {
    command
        .get_envs()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.map(|value| value.to_string_lossy().into_owned()),
            )
        })
        .collect()
}

/// A named pipe at `path`, its folder made first, with no writer: a reader
/// that opened it waiting would wait for ever.
#[track_caller]
pub(super) fn make_named_pipe(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let named = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `named` is a valid NUL-terminated path for this call.
    assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), 0o600) }, 0);
}

pub(super) fn bwrap_bind_position(
    args: &[OsString],
    flag: &str,
    source: &Path,
    destination: &Path,
) -> Option<usize> {
    args.windows(3).position(|window| {
        window[0] == OsStr::new(flag)
            && window[1] == source.as_os_str()
            && window[2] == destination.as_os_str()
    })
}

pub(super) fn bwrap_binds(
    args: &[OsString],
    flag: &str,
    source: &Path,
    destination: &Path,
) -> bool {
    bwrap_bind_position(args, flag, source, destination).is_some()
}

pub(super) fn has_arg_sequence(args: &[OsString], expected: &[&OsStr]) -> bool {
    if expected.is_empty() {
        return true;
    }
    args.windows(expected.len()).any(|window| {
        window
            .iter()
            .zip(expected)
            .all(|(argument, wanted)| argument.as_os_str() == *wanted)
    })
}

#[track_caller]
pub(super) fn validation_bwrap_command(
    paths: &ManagerPaths,
    vm_lock: Option<&Path>,
    proof_store: &Path,
) -> Command {
    let mut command = Command::new(BWRAP_PATH);
    configure_validation_sandbox_filesystem(&mut command, paths, vm_lock, proof_store, None)
        .unwrap();
    command
}

#[track_caller]
pub(super) fn setup_plain_cargo_project(cargo_toml: &str) -> TempDir {
    let project = TempDir::new().unwrap();
    copy_plain_cargo_script_bundle(
        &repository_root().join("scripts"),
        &project.path().join("scripts"),
    );
    copy_rustup_selector(project.path());
    fs::create_dir_all(project.path().join("src")).unwrap();
    fs::copy(
        repository_root().join("src/locations.conf"),
        project.path().join("src/locations.conf"),
    )
    .unwrap();
    seeddesk_atomic_file::write(project.path().join("Cargo.toml"), cargo_toml).unwrap();
    project
}

/// A repository and resolved [`ManagerPaths`] with a scratch worktree at
/// `base_oid`, without calling [`test_shared`] (which eagerly prepares a
/// toolchain and scheduler stand-in).
#[track_caller]
pub(super) fn scratch_paths_fixture() -> (TempDir, String, ManagerPaths) {
    let (repository, base_oid) = initialize_repository();
    let paths = resolve_paths(Some(repository.path()), None, None).unwrap();
    add_worktree(repository.path(), &paths.scratch_worktree, &base_oid);
    (repository, base_oid, paths)
}

/// Point the account runtime of this thread's sandboxes at a fixture home,
/// so no test masks or writes the account's real runtime.
#[must_use]
#[track_caller]
pub(super) fn fixture_account_runtime(
    home: &Path,
) -> (seeddesk_core::locations::RuntimeLocations, impl Drop) {
    let layout =
        seeddesk_core::locations::RuntimeLocations::test_account(unsafe { libc::geteuid() }, home);
    seeddesk_core::runtime_installation::prepare_storage(&layout).unwrap();
    TEST_ACCOUNT_RUNTIME.with(|value| *value.borrow_mut() = Some(layout.clone()));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_ACCOUNT_RUNTIME.with(|value| *value.borrow_mut() = None);
        }
    }
    (layout, Reset)
}

/// Namespace creation can fail briefly while the suite starts many sandboxes;
/// retry with exponential backoff until `run` yields `Some`.
#[track_caller]
pub(super) fn retry_bwrap_namespace<T>(mut run: impl FnMut() -> Option<T>) -> Option<T> {
    for attempt in 0..5_u32 {
        if attempt > 0 {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt the kernel refusing a namespace while many
            // sandboxes start announces nothing a retry could wait for
            thread::sleep(Duration::from_millis(200 << attempt));
        }
        if let Some(value) = run() {
            return Some(value);
        }
    }
    None
}

#[track_caller]
pub(super) fn commit_all(repository: &Path, message: &str) -> String {
    git_success(repository, ["add", "--all"], "stage test change").unwrap();
    git_success(
        repository,
        ["commit", "--quiet", "-m", message],
        "commit test change",
    )
    .unwrap();
    head_oid(repository)
}

#[track_caller]
pub(super) fn commit_path(repository: &Path, path: &str, contents: &str, message: &str) -> String {
    let target = repository.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(target, contents).unwrap();
    commit_all(repository, message)
}

#[track_caller]
pub(super) fn commit_parents(repository: &Path, oid: &str) -> Vec<String> {
    git_stdout(repository, ["rev-list", "--parents", "-n", "1", oid])
        .unwrap()
        .split_whitespace()
        .skip(1)
        .map(str::to_owned)
        .collect()
}

#[track_caller]
pub(super) fn commit_subject(repository: &Path, oid: &str) -> String {
    git_stdout(repository, ["show", "-s", "--format=%s", oid]).unwrap()
}

#[track_caller]
pub(super) fn merge_no_ff(worktree: &Path, target: &str, message: &str) -> String {
    git_success(
        worktree,
        ["merge", "--quiet", "--no-ff", "-m", message, target],
        "merge test branch",
    )
    .unwrap();
    head_oid(worktree)
}

#[track_caller]
pub(super) fn head_oid(worktree: &Path) -> String {
    ref_oid(worktree, "HEAD")
}

#[track_caller]
pub(super) fn ref_oid(repository: &Path, reference: &str) -> String {
    git_stdout(repository, ["rev-parse", reference]).unwrap()
}

#[track_caller]
pub(super) fn current_branch(repository: &Path) -> String {
    git_stdout(repository, ["symbolic-ref", "--short", "HEAD"]).unwrap()
}

#[track_caller]
pub(super) fn reset_hard(repository: &Path, oid: &str) {
    git_success(
        repository,
        ["reset", "--hard", oid],
        "reset test repository",
    )
    .unwrap();
}

#[track_caller]
pub(super) fn commit_and_reset(
    repository: &Path,
    base_oid: &str,
    path: &str,
    contents: &str,
    message: &str,
) -> String {
    let oid = commit_path(repository, path, contents, message);
    reset_hard(repository, base_oid);
    oid
}

#[track_caller]
pub(super) fn add_worktree(repository: &Path, worktree: &Path, oid: &str) {
    let output = run_git_os(
        repository,
        [
            OsString::from("worktree"),
            OsString::from("add"),
            OsString::from("--detach"),
            worktree.as_os_str().to_os_string(),
            OsString::from(oid),
        ],
    )
    .unwrap();
    require_git_success(&output, "create test worktree").unwrap();
}

#[track_caller]
pub(super) fn add_branch_worktree(repository: &Path, worktree: &Path, branch: &str, oid: &str) {
    let output = run_git_os(
        repository,
        [
            OsString::from("worktree"),
            OsString::from("add"),
            OsString::from("--quiet"),
            OsString::from("-b"),
            OsString::from(branch),
            worktree.as_os_str().to_os_string(),
            OsString::from(oid),
        ],
    )
    .unwrap();
    require_git_success(&output, "create branch test worktree").unwrap();
}

#[track_caller]
pub(super) fn remove_worktree(repository: &Path, worktree: &Path) {
    let output = run_git_os(
        repository,
        [
            OsString::from("worktree"),
            OsString::from("remove"),
            OsString::from("--force"),
            worktree.as_os_str().to_os_string(),
        ],
    )
    .unwrap();
    require_git_success(&output, "remove test worktree").unwrap();
}

#[track_caller]
pub(super) fn test_git_path(worktree: &Path, name: &str) -> PathBuf {
    let reported = PathBuf::from(git_stdout(worktree, ["rev-parse", "--git-path", name]).unwrap());
    if reported.is_absolute() {
        reported
    } else {
        worktree.join(reported)
    }
}

#[track_caller]
pub(super) fn write_git_ref_lock(repository: &Path, reference: &str) -> PathBuf {
    let reference_path = test_git_path(repository, reference);
    fs::create_dir_all(reference_path.parent().unwrap()).unwrap();
    let mut lock_name = reference_path.into_os_string();
    lock_name.push(".lock");
    let lock_path = PathBuf::from(lock_name);
    seeddesk_atomic_file::write(&lock_path, "busy\n").unwrap();
    lock_path
}

#[track_caller]
pub(super) fn test_shared(paths: ManagerPaths, persistent: PersistentState) -> Shared {
    if paths.scratch_worktree.join("rust-toolchain.toml").is_file() {
        prepare_test_toolchain(&paths);
    }
    install_test_scheduler_owner_publisher(&paths);
    Shared {
        paths,
        check_host_storage: |paths| {
            seeddesk_workflow::gate_checkpoint::check_host_storage_with(paths, |_| {
                Ok(seeddesk_workflow::gate_checkpoint::HOST_BOOKKEEPING_BYTES)
            })
        },
        validation_command: ValidationCommand {
            prerequisite_program: PathBuf::from("/bin/true"),
            prerequisite_arguments: Vec::new(),
            program: PathBuf::from("/bin/true"),
            arguments: Vec::new(),
            unsandboxed: false,
        },
        // The first model a choice can take, so every test is deterministic;
        // a test of the choice itself injects another.
        pick_repair_model: |_| 0,
        manager_pid: std::process::id(),
        boot_id: "test-boot".to_owned(),
        state: Arc::new(Mutex::new(RuntimeState {
            persistent,
            events: EventHistory::default(),
            reconcile_generation: 0,
            next_reconcile_unix_ms: unix_millis(),
            shutdown: false,
            activity: None,
            cancel_validation: None,
            dependency_approval: None,
            pending_dependency_decline: None,
            dependency_verified_repositories: HashSet::new(),
        })),
        changed: Arc::new(Condvar::new()),
        supervision: seeddesk_wait::Signal::new(),
        git_operation: Mutex::new(()),
        active_clients: AtomicUsize::new(0),
        mutator_workspace_cleanup_workers: Arc::new(seeddesk_wait::Shared::new(0)),
        conflict_notices: Mutex::new(HashMap::new()),
        chat_cleanup_problems: Arc::default(),
        canonical_lock_contended: AtomicBool::new(false),
        canonical_lock_watcher_active: AtomicBool::new(false),
        early_dependency_judge_workers: Arc::new(AtomicUsize::new(0)),
        dependency_judge: None,
    }
}

/// Sandboxed validations register their launcher with the installed scheduler via the Mutator CLI
/// client in the shared state directory; this stand-in accepts that request the same way.
#[track_caller]
pub(super) fn install_test_scheduler_owner_publisher(paths: &ManagerPaths) {
    let client = paths
        .shared_state_directory
        .join(seeddesk_workflow::merge_manager_protocol::MUTATOR_COMMAND_LINE_CLIENT);
    if client.exists() {
        return;
    }
    write_executable_script(&client, "#!/bin/sh\ncat >/dev/null\nexit 0\n", 0o755);
}

#[track_caller]
pub(super) fn prepare_test_toolchain(paths: &ManagerPaths) {
    let pin = read_toolchain_pin(&paths.scratch_worktree).unwrap();
    prepare_toolchain_with(paths, &pin, fixture_toolchain_install).unwrap();
}

#[track_caller]
pub(super) fn write_test_complete_release(worktree: &Path) {
    let release = worktree.join("target/release");
    fs::create_dir_all(&release).unwrap();
    for name in seeddesk_core::canonical_build::REQUIRED_CANONICAL_BUILD_OUTPUTS {
        let artifact = release.join(name);
        seeddesk_atomic_file::write(&artifact, format!("validated {name}\n")).unwrap();
        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[track_caller]
pub(super) fn acquire_exclusive_lock(path: &Path, purpose: CrossProcessLockPurpose) -> HeldFlock {
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .unwrap();
    HeldFlock::acquire(lock_file, LockMode::Exclusive, true, purpose)
        .unwrap()
        .expect("the test cross-process lock is free")
}

pub(super) enum FakeStaging {
    Staged,
    /// Requests fail with an ordinary error until the numbered one, which
    /// succeeds: how a launch-operation lock held for a moment looks.
    StagedFromAttempt(u32),
    /// Requests fail while another file description holds `lock`, as the real
    /// controller does while a launch-operation lock is held.
    RefusedWhileLocked(PathBuf),
    /// Every request is refused with the controller's bundle-rejection code.
    Refused,
}

/// Replaces the release controller with a script that logs each arg per line to `record` and mimics
/// `stage`. Retention copies it into the proof beside its artifacts so a landing runs it directly.
#[track_caller]
pub(super) fn install_recording_controller(release: &Path, record: &Path, staging: FakeStaging) {
    let record = record.display();
    let success = format!(
        "echo 'Staged canonical SeedDesk generation {}'; exit 0",
        "c".repeat(64)
    );
    let body = match staging {
        FakeStaging::Staged => success,
        FakeStaging::StagedFromAttempt(attempt) => format!(
            "if [ \"$(grep -c '^stage$' '{record}')\" -ge {attempt} ]; then {success}; fi\necho 'the SeedDesk launch-operation lock is held' >&2; exit 1"
        ),
        FakeStaging::RefusedWhileLocked(lock) => {
            let lock = lock.display();
            format!(
                "if /usr/bin/flock --nonblock '{lock}' true; then {success}; fi\necho 'the SeedDesk launch-operation lock {lock} is held; published acquisition context is unavailable' >&2; exit 1"
            )
        }
        FakeStaging::Refused => format!(
            "echo 'desktop manifest build does not match the executable build' >&2; exit {CONTROLLER_BUNDLE_REJECTION_EXIT_CODE}"
        ),
    };
    let controller = release.join("seeddeskctl");
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{record}'\n{body}\n"); // atomic-write: exempt appended per run, read after each controller run exited
    write_executable_script(&controller, script, 0o700);
}

pub(super) fn recorded_stage_requests(record: &Path) -> Vec<Vec<String>> {
    let mut requests: Vec<Vec<String>> = Vec::new();
    for line in fs::read_to_string(record).unwrap_or_default().lines() {
        if line == "stage" {
            requests.push(vec![line.to_owned()]);
        } else if let Some(request) = requests.last_mut() {
            request.push(line.to_owned());
        }
    }
    requests
}

/// The `stage` request a canonical `make check` would make for one retained
/// complete release, as the fixture release lays it out.
pub(super) fn expected_stage_request(proof: &Path) -> Vec<String> {
    let mut request = vec![
        "stage".to_owned(),
        "--desktop".to_owned(),
        proof.join("seeddesk-desktop").display().to_string(),
        "--renderer".to_owned(),
        proof.join("seeddesk-renderer").display().to_string(),
    ];
    for artifact in ["app-catalog", "merge-manager", "mutator", "recorder"] {
        request.push("--application".to_owned());
        request.push(format!(
            "{artifact}={}",
            proof.join(format!("seeddesk-{artifact}")).display()
        ));
    }
    request
}

pub(super) fn retained_proof_directory(shared: &Shared, oid: &str) -> PathBuf {
    shared
        .paths
        .git_common_directory
        .join(seeddesk_core::canonical_build::CANONICAL_BUILD_STORE_RELATIVE)
        .join(oid)
}

pub(super) fn diagnostic_messages(state: &RuntimeState) -> Vec<String> {
    state
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            ManagerEventKind::Diagnostic { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn has_diagnostic_matching(state: &RuntimeState, needles: &[&str]) -> bool {
    state.events.iter().any(|event| {
        matches!(
            &event.kind,
            ManagerEventKind::Diagnostic { message }
                if needles.iter().all(|needle| message.contains(needle))
        )
    })
}

pub(super) fn has_waiting_event_containing(state: &RuntimeState, needles: &[&str]) -> bool {
    state.events.iter().any(|event| {
        matches!(
            &event.kind,
            ManagerEventKind::Waiting { reason }
                if needles.iter().all(|needle| reason.contains(needle))
        )
    })
}

pub(super) fn has_blocked_event(state: &RuntimeState) -> bool {
    state
        .events
        .iter()
        .any(|event| matches!(event.kind, ManagerEventKind::Blocked { .. }))
}

pub(super) fn proposal_status_events(
    state: &RuntimeState,
    proposal_id: &str,
) -> Vec<ProposalStatus> {
    state
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: changed,
                status,
            } if changed == proposal_id => Some(status.clone()),
            _ => None,
        })
        .collect()
}

#[track_caller]
pub(super) fn read_persisted_state(paths: &ManagerPaths) -> PersistentState {
    serde_json::from_slice(&fs::read(&paths.state_path).unwrap()).unwrap()
}

#[track_caller]
pub(super) fn proposal_status(shared: &Shared, proposal_id: &str) -> ProposalStatus {
    shared
        .lock_state()
        .unwrap()
        .persistent
        .proposals
        .iter()
        .find(|proposal| proposal.proposal_id == proposal_id)
        .unwrap()
        .status
        .clone()
}

#[track_caller]
pub(super) fn publication_events(shared: &Shared, oid: &str) -> (bool, bool, Vec<String>) {
    let state = shared.lock_state().unwrap();
    let started = state.events.iter().any(|event| {
        matches!(&event.kind, ManagerEventKind::PublicationStarted { oid: started } if started == oid)
    });
    let finished = state.events.iter().any(|event| {
        matches!(&event.kind, ManagerEventKind::PublicationFinished { oid: finished } if finished == oid)
    });
    let diagnostics = diagnostic_messages(&state);
    (started, finished, diagnostics)
}

pub(super) fn test_empty_persistent(phase: ManagerPhase) -> PersistentState {
    PersistentState {
        schema: STATE_SCHEMA,
        repository_root: PathBuf::from("/repo"),
        phase,
        pause_requested: None,
        canonical: CanonicalState::default(),
        integration: IntegrationState {
            repositories: Vec::new(),
            reference: INTEGRATION_REFERENCE.to_owned(),
            scratch_worktree: PathBuf::from("/scratch"),
            oid: None,
            validated_oid: None,
            pending_publication_oid: None,
            prepared_candidate_id: None,
            expected_canonical_candidate_id: None,
            validation: None,
        },
        publication_debt: None,
        pending_landing: None,
        proposals: Vec::new(),
        repairs: Vec::new(),
        stable_repair_authorization: None,
        person_accepted_repairs: Vec::new(),
        open_dependency_decline: None,
        next_event_id: 1,
        validation_attempt: 0,
        validation_failures_since_merge: 0,
        validation_environment: new_validation_environment(),
        repository_pushes_follow: BTreeMap::new(),
        declined_remote_work: Vec::new(),
    }
}

pub(super) fn test_persistent(
    repository: &Path,
    scratch: PathBuf,
    branch: String,
    base_oid: &str,
    phase: ManagerPhase,
) -> PersistentState {
    let mut state = test_empty_persistent(phase);
    state.repository_root = repository.to_path_buf();
    state.canonical = CanonicalState {
        branch: Some(branch),
        observed_oid: Some(base_oid.to_owned()),
        integration_base_oid: Some(base_oid.to_owned()),
        clean: true,
        observed_unix_ms: Some(unix_millis()),
    };
    state.integration.scratch_worktree = scratch;
    state.integration.oid = Some(base_oid.to_owned());
    state.integration.prepared_candidate_id = Some(TEST_CANDIDATE_ID.to_owned());
    state.integration.expected_canonical_candidate_id = Some("d".repeat(64));
    state
}

pub(super) fn test_synthetic_persistent(base_oid: &str, phase: ManagerPhase) -> PersistentState {
    test_persistent(
        Path::new("/repo"),
        PathBuf::from("/scratch"),
        "main".to_owned(),
        base_oid,
        phase,
    )
}

pub(super) fn clear_integration_state(persistent: &mut PersistentState) {
    persistent.integration.oid = None;
    persistent.canonical.integration_base_oid = None;
}

pub(super) fn test_pending_landing(from_oid: &str, to_oid: &str) -> PendingLanding {
    PendingLanding {
        from_oid: from_oid.to_owned(),
        to_oid: to_oid.to_owned(),
        expected_candidate_id: String::new(),
        observed_build_oid: String::new(),
    }
}

#[track_caller]
pub(super) fn test_repair_record(
    operation_id: &str,
    oid: &str,
    model: RepairModel,
) -> RepairRecord {
    RepairRecord {
        repositories: Vec::new(),
        operation_id: operation_id.to_owned(),
        operation: GitOperationKind::ValidationFailure,
        proposal_id: None,
        backend: model.recorded_backend().unwrap(),
        model,
        exhausted_terminal_models: Vec::new(),
        unknown_usage_terminal_failures: Vec::new(),
        clean_validation_retry: false,
        returned_results: 0,
        failure: None,
        before_oid: oid.to_owned(),
        target_oid: oid.to_owned(),
        resulting_oid: None,
        status: RepairStatus::AwaitingEdits,
        attempt: 1,
        created_unix_ms: 1,
        repair_chat: None,
        instruction_id: None,
        notice: None,
    }
}

pub(super) fn test_failed_validation(
    oid: &str,
    attempt: u32,
    output_path: PathBuf,
) -> ValidationRecord {
    ValidationRecord {
        oid: oid.to_owned(),
        attempt,
        started_unix_ms: 1,
        completed_unix_ms: Some(2),
        success: Some(false),
        output_path,
    }
}

pub(super) fn test_active_validation(
    oid: &str,
    attempt: u32,
    started_unix_ms: u64,
    output_path: PathBuf,
) -> ValidationRecord {
    ValidationRecord {
        oid: oid.to_owned(),
        attempt,
        started_unix_ms,
        completed_unix_ms: None,
        success: None,
        output_path,
    }
}

pub(super) fn test_submission<'a>(
    chat_id: &'a str,
    title: &'a str,
    worktree: &'a Path,
    base_oid: &'a str,
    commit_oid: &'a str,
) -> ProposalSubmission<'a> {
    ProposalSubmission {
        automatic: false,
        repositories: &[],
        chat_id,
        backend: RecordedRepairBackend::Codex,
        model: RepairModel::CodexSol,
        title,
        worktree,
        base_oid,
        commit_oid,
        hot_reloadable: true,
        documentation_only: false,
    }
}

pub(super) struct TestManagerFixture {
    pub(super) repository: TempDir,
    pub(super) base_oid: String,
    pub(super) branch: String,
    pub(super) shared: Shared,
    /// Where [`Self::submission`] makes each chat's linked worktree.
    pub(super) chats: TempDir,
}

impl TestManagerFixture {
    #[track_caller]
    pub(super) fn new() -> Self {
        Self::builder().build()
    }

    #[track_caller]
    pub(super) fn with_git_state(name: &str) -> Self {
        Self::builder().git_state(name).build()
    }

    #[track_caller]
    pub(super) fn builder() -> TestManagerBuilder {
        let (repository, base_oid) = initialize_repository();
        Self::from_repository(repository, base_oid)
    }

    #[track_caller]
    pub(super) fn builder_at(directory: TempDir) -> TestManagerBuilder {
        let (repository, base_oid) = initialize_repository_at(directory);
        Self::from_repository(repository, base_oid)
    }

    #[track_caller]
    pub(super) fn from_repository(repository: TempDir, base_oid: String) -> TestManagerBuilder {
        let branch = current_branch(repository.path());
        TestManagerBuilder {
            repository,
            base_oid,
            branch,
            state_directory: None,
            create_validation_dir: false,
            scratch_oid: None,
            integration_ref_oid: None,
            integration_oid_override: None,
            validated_oid: None,
            clear_integration: false,
            phase: ManagerPhase::Idle,
            unused_scratch: false,
            pending_landing: None,
            proposals: Vec::new(),
            repairs: Vec::new(),
        }
    }

    pub(super) fn repo(&self) -> &Path {
        self.repository.path()
    }

    pub(super) fn scratch(&self) -> &Path {
        &self.shared.paths.scratch_worktree
    }

    pub(super) fn paths(&self) -> &ManagerPaths {
        &self.shared.paths
    }

    #[track_caller]
    pub(super) fn head(&self) -> String {
        head_oid(self.repo())
    }

    #[track_caller]
    pub(super) fn scratch_head(&self) -> String {
        head_oid(self.scratch())
    }

    #[track_caller]
    pub(super) fn integration_ref_oid(&self) -> String {
        ref_oid(self.repo(), INTEGRATION_REFERENCE)
    }

    #[track_caller]
    pub(super) fn commit(&self, path: &str, contents: &str, message: &str) -> String {
        commit_path(self.repo(), path, contents, message)
    }

    #[track_caller]
    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        self.shared.lock_state().unwrap()
    }

    #[track_caller]
    pub(super) fn proposal_status(&self, proposal_id: &str) -> ProposalStatus {
        proposal_status(&self.shared, proposal_id)
    }

    /// A submission from the chat `chat_id`'s own worktree, a linked
    /// worktree of the fixture's repository standing on `commit_oid`, as
    /// every proposal is submitted from.
    pub(super) fn submission<'a>(
        &'a self,
        chat_id: &'a str,
        title: &'a str,
        commit_oid: &'a str,
    ) -> ProposalSubmission<'a> {
        let worktree = self.chat_worktree(chat_id, commit_oid);
        test_submission(chat_id, title, worktree, &self.base_oid, commit_oid)
    }

    /// The chat `chat_id`'s linked worktree, made on its first use and moved
    /// to `commit_oid` on every one.
    #[track_caller]
    pub(super) fn chat_worktree(&self, chat_id: &str, commit_oid: &str) -> &'static Path {
        let worktree = fs::canonicalize(self.chats.path()).unwrap().join(chat_id);
        if fs::symlink_metadata(&worktree).is_ok() {
            reset_hard(&worktree, commit_oid);
        } else {
            add_worktree(self.repo(), &worktree, commit_oid);
        }
        // A submission borrows its worktree's path; a test's few paths live
        // as long as the test process.
        Box::leak(worktree.into_boxed_path())
    }
}

pub(super) struct TestManagerBuilder {
    pub(super) repository: TempDir,
    pub(super) base_oid: String,
    pub(super) branch: String,
    state_directory: Option<PathBuf>,
    create_validation_dir: bool,
    scratch_oid: Option<String>,
    integration_ref_oid: Option<String>,
    integration_oid_override: Option<Option<String>>,
    validated_oid: Option<String>,
    clear_integration: bool,
    phase: ManagerPhase,
    unused_scratch: bool,
    pending_landing: Option<PendingLanding>,
    proposals: Vec<ProposalRecord>,
    repairs: Vec<RepairRecord>,
}

impl TestManagerBuilder {
    pub(super) fn repo(&self) -> &Path {
        self.repository.path()
    }

    #[track_caller]
    pub(super) fn commit(&self, path: &str, contents: &str, message: &str) -> String {
        commit_path(self.repo(), path, contents, message)
    }

    #[track_caller]
    pub(super) fn commit_and_reset(&self, path: &str, contents: &str, message: &str) -> String {
        commit_and_reset(self.repo(), &self.base_oid, path, contents, message)
    }

    #[track_caller]
    pub(super) fn advance_base(&mut self, path: &str, contents: &str, message: &str) -> String {
        let oid = commit_path(self.repo(), path, contents, message);
        self.base_oid = oid.clone();
        oid
    }

    #[track_caller]
    pub(super) fn reset_to_base(&self) {
        reset_hard(self.repo(), &self.base_oid);
    }

    pub(super) fn git_state(mut self, name: &str) -> Self {
        self.state_directory = Some(self.repository.path().join(".git").join(name));
        self
    }

    pub(super) fn validation_dir(mut self) -> Self {
        self.create_validation_dir = true;
        self
    }

    pub(super) fn scratch(mut self) -> Self {
        self.scratch_oid = Some(self.base_oid.clone());
        self
    }

    pub(super) fn scratch_at(mut self, oid: impl Into<String>) -> Self {
        self.scratch_oid = Some(oid.into());
        self
    }

    pub(super) fn integration_ref(mut self, oid: impl Into<String>) -> Self {
        self.integration_ref_oid = Some(oid.into());
        self
    }

    pub(super) fn with_scratch(mut self) -> Self {
        let oid = self.base_oid.clone();
        self.scratch_oid = Some(oid.clone());
        self.integration_ref_oid = Some(oid);
        self
    }

    pub(super) fn integrated_at(mut self, oid: impl Into<String>) -> Self {
        let oid = oid.into();
        self.scratch_oid = Some(oid.clone());
        self.integration_ref_oid = Some(oid.clone());
        self.integration_oid_override = Some(Some(oid));
        self
    }

    pub(super) fn integration_oid(mut self, oid: Option<String>) -> Self {
        self.integration_oid_override = Some(oid);
        self
    }

    pub(super) fn validated_oid(mut self, oid: impl Into<String>) -> Self {
        self.validated_oid = Some(oid.into());
        self
    }

    pub(super) fn validated_at(self, oid: impl Into<String>) -> Self {
        let oid = oid.into();
        self.integrated_at(oid.clone()).validated_oid(oid)
    }

    /// Clear `integration.oid` and `canonical.integration_base_oid` before any
    /// explicit overrides or `build_with` configuration run.
    pub(super) fn uninitialized_integration(mut self) -> Self {
        self.clear_integration = true;
        self
    }

    pub(super) fn in_landing(mut self, from_oid: &str, to_oid: &str) -> Self {
        self.phase = ManagerPhase::Landing {
            expected_canonical_oid: from_oid.to_owned(),
            integration_oid: to_oid.to_owned(),
        };
        self.pending_landing = Some(test_pending_landing(from_oid, to_oid));
        self
    }

    pub(super) fn unused_scratch(mut self) -> Self {
        self.unused_scratch = true;
        self
    }

    pub(super) fn phase(mut self, phase: ManagerPhase) -> Self {
        self.phase = phase;
        self
    }

    pub(super) fn pending_landing(mut self, landing: PendingLanding) -> Self {
        self.pending_landing = Some(landing);
        self
    }

    pub(super) fn proposal(mut self, proposal: ProposalRecord) -> Self {
        self.proposals.push(proposal);
        self
    }

    pub(super) fn with_proposal(
        mut self,
        make: impl FnOnce(&Path, &str) -> ProposalRecord,
    ) -> Self {
        let proposal = make(self.repository.path(), &self.base_oid);
        self.proposals.push(proposal);
        self
    }

    pub(super) fn repair(mut self, repair: RepairRecord) -> Self {
        self.repairs.push(repair);
        self
    }

    pub(super) fn awaiting_repair_approval(
        mut self,
        operation_id: &str,
        before_oid: &str,
        repaired_oid: &str,
        status: RepairStatus,
        attempt: u32,
    ) -> Self {
        self.phase = ManagerPhase::AwaitingRepairApproval {
            operation_id: operation_id.to_owned(),
            repaired_oid: repaired_oid.to_owned(),
        };
        self.repairs.push(RepairRecord {
            resulting_oid: Some(repaired_oid.to_owned()),
            status,
            attempt,
            created_unix_ms: unix_millis(),
            ..test_repair_record(operation_id, before_oid, RepairModel::CodexSol)
        });
        self
    }

    #[track_caller]
    pub(super) fn build_parts(
        self,
        configure: impl FnOnce(&mut ManagerPaths, &mut PersistentState),
    ) -> (TempDir, String, String, ManagerPaths, PersistentState) {
        let mut paths = resolve_paths(
            Some(self.repository.path()),
            self.state_directory.as_deref(),
            None,
        )
        .unwrap();
        if self.create_validation_dir {
            fs::create_dir_all(&paths.validation_directory).unwrap();
        }
        if let Some(oid) = &self.scratch_oid {
            add_worktree(self.repository.path(), &paths.scratch_worktree, oid);
        }
        if let Some(oid) = &self.integration_ref_oid {
            update_ref(self.repository.path(), INTEGRATION_REFERENCE, oid).unwrap();
        }
        let scratch = if self.unused_scratch {
            self.repository.path().join("unused-scratch")
        } else {
            paths.scratch_worktree.clone()
        };
        let mut persistent = test_persistent(
            self.repository.path(),
            scratch,
            self.branch.clone(),
            &self.base_oid,
            self.phase,
        );
        if self.clear_integration {
            clear_integration_state(&mut persistent);
        }
        if let Some(oid) = self.integration_oid_override {
            persistent.integration.oid = oid;
        }
        if let Some(oid) = self.validated_oid {
            persistent.integration.validated_oid = Some(oid);
        }
        persistent.pending_landing = self.pending_landing;
        persistent.proposals.extend(self.proposals);
        persistent.repairs.extend(self.repairs);
        configure(&mut paths, &mut persistent);
        (
            self.repository,
            self.base_oid,
            self.branch,
            paths,
            persistent,
        )
    }

    #[track_caller]
    pub(super) fn build(self) -> TestManagerFixture {
        self.build_with(|_, _| {})
    }

    #[track_caller]
    pub(super) fn build_with(
        self,
        configure: impl FnOnce(&mut ManagerPaths, &mut PersistentState),
    ) -> TestManagerFixture {
        let (repository, base_oid, branch, paths, persistent) = self.build_parts(configure);
        TestManagerFixture {
            repository,
            base_oid,
            branch,
            shared: test_shared(paths, persistent),
            chats: TempDir::new().unwrap(),
        }
    }
}

#[track_caller]
pub(super) fn test_manager_for(
    repository: &Path,
    state_directory: Option<&Path>,
    base_oid: &str,
    phase: ManagerPhase,
    configure: impl FnOnce(&mut ManagerPaths, &mut PersistentState),
) -> Shared {
    let mut paths = resolve_paths(Some(repository), state_directory, None).unwrap();
    let branch = current_branch(repository);
    let mut persistent = test_persistent(
        repository,
        paths.scratch_worktree.clone(),
        branch,
        base_oid,
        phase,
    );
    configure(&mut paths, &mut persistent);
    test_shared(paths, persistent)
}

pub(super) fn test_proposal(
    proposal_id: &str,
    worktree: &Path,
    base_oid: &str,
    commit_oid: &str,
    status: ProposalStatus,
) -> ProposalRecord {
    ProposalRecord {
        submitted_automatically: false,
        repositories: Vec::new(),
        proposal_id: proposal_id.to_owned(),
        chat_id: "chat-test".to_owned(),
        backend: RecordedRepairBackend::Codex,
        model: RepairModel::CodexSol,
        title: "test proposal".to_owned(),
        worktree: worktree.to_path_buf(),
        base_oid: base_oid.to_owned(),
        commit_oid: commit_oid.to_owned(),
        hot_reloadable: true,
        documentation_only: false,
        approved_unreviewed: false,
        submitted_unix_ms: unix_millis(),
        approved_unix_ms: Some(unix_millis()),
        approval_candidate_id: None,
        approval_activation_token: None,
        person_approved_range: Some(ApprovedRange {
            base_oid: base_oid.to_owned(),
            commit_oid: commit_oid.to_owned(),
        }),
        status,
    }
}

pub(super) fn test_stable_proposal(
    proposal_id: &str,
    worktree: &Path,
    base_oid: &str,
    commit_oid: &str,
    status: ProposalStatus,
) -> ProposalRecord {
    let mut proposal = test_proposal(proposal_id, worktree, base_oid, commit_oid, status);
    proposal.hot_reloadable = false;
    proposal
}

pub(super) fn test_documentation_proposal(
    proposal_id: &str,
    worktree: &Path,
    base_oid: &str,
    commit_oid: &str,
    status: ProposalStatus,
) -> ProposalRecord {
    let mut proposal = test_stable_proposal(proposal_id, worktree, base_oid, commit_oid, status);
    proposal.documentation_only = true;
    proposal
}

pub(super) fn test_integrated_proposal(
    proposal_id: &str,
    worktree: &Path,
    base_oid: &str,
    commit_oid: &str,
    integration_oid: &str,
) -> ProposalRecord {
    test_proposal(
        proposal_id,
        worktree,
        base_oid,
        commit_oid,
        ProposalStatus::Integrated {
            integration_oid: integration_oid.to_owned(),
        },
    )
}

pub(super) fn attach_test_approval(proposal: &mut ProposalRecord) {
    proposal.approval_candidate_id = Some(TEST_CANDIDATE_ID.to_owned());
    proposal.approval_activation_token = Some(TEST_ACTIVATION_TOKEN.to_owned());
}

pub(super) fn test_approved_proposal(
    proposal_id: &str,
    worktree: &Path,
    base_oid: &str,
    commit_oid: &str,
    status: ProposalStatus,
) -> ProposalRecord {
    let mut proposal = test_proposal(proposal_id, worktree, base_oid, commit_oid, status);
    attach_test_approval(&mut proposal);
    proposal
}

pub(super) fn succeeded_git_output() -> GitOutput {
    GitOutput {
        status: ExitStatus::from_raw(0),
        stdout: String::new(),
        stderr: String::new(),
    }
}

pub(super) fn failed_git_output(message: &str) -> GitOutput {
    GitOutput {
        status: ExitStatus::from_raw(1 << 8),
        stdout: String::new(),
        stderr: message.to_owned(),
    }
}

#[track_caller]
pub(super) fn landed_validation_repair_fixture(
    repair_status: RepairStatus,
) -> (TempDir, Shared, String, String, String) {
    let builder = TestManagerFixture::builder();
    let pending_oid = builder.commit(
        "crates/seeddesk-desktop/src/main.rs",
        "fn main() { println!(\"landed validation failure\"); }\n",
        "landed validation failure",
    );
    let base_oid = builder.base_oid.clone();
    let operation_id = "landed-validation-repair".to_owned();
    let fixture = builder
        .git_state("landed-validation-repair-state")
        .validation_dir()
        .integrated_at(&pending_oid)
        .phase(test_repair_chat_phase(
            operation_id.clone(),
            GitOperationKind::ValidationFailure,
            Some("landed-proposal".to_owned()),
        ))
        .build_with(|paths, persistent| {
            persistent.canonical.observed_oid = Some(pending_oid.clone());
            persistent.canonical.integration_base_oid = Some(pending_oid.clone());
            persistent.integration.pending_publication_oid = Some(pending_oid.clone());
            persistent.integration.validation = Some(test_failed_validation(
                &pending_oid,
                2,
                paths.validation_directory.join("landed-failure.log"),
            ));
            persistent.proposals.push(test_proposal(
                "landed-proposal",
                &persistent.repository_root,
                &base_oid,
                &pending_oid,
                ProposalStatus::AwaitingConflictRepair {
                    operation_id: operation_id.clone(),
                },
            ));
            persistent.repairs.push(RepairRecord {
                proposal_id: Some("landed-proposal".to_owned()),
                status: repair_status,
                attempt: 2,
                created_unix_ms: unix_millis(),
                ..test_repair_record(&operation_id, &pending_oid, RepairModel::CodexAstra63)
            });
        });
    (
        fixture.repository,
        fixture.shared,
        fixture.base_oid,
        pending_oid,
        operation_id,
    )
}

/// The phase of a repair its chat is carrying, for fixtures that only care
/// which repair it is: recovery rebuilds the rest from the repair record.
pub(super) fn test_repair_chat_phase(
    operation_id: String,
    operation: GitOperationKind,
    proposal_id: Option<String>,
) -> ManagerPhase {
    ManagerPhase::RepairingInChat {
        repositories: Vec::new(),
        operation_id,
        operation,
        proposal_id,
        base_oid: String::new(),
        incoming_oid: None,
        validation_output_path: None,
        model: RepairModel::CodexAstra63,
        attempt: 0,
        instruction_id: None,
        notice: None,
        repair_chat: None,
    }
}

#[track_caller]
fn update_mutator_settings(shared: &Shared, key: &str, value: serde_json::Value) {
    let directory = &shared.paths.shared_state_directory;
    fs::create_dir_all(directory).unwrap();
    let path = directory.join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
    let mut settings: serde_json::Map<String, serde_json::Value> = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            serde_json::Map::from_iter([("schema".to_owned(), serde_json::json!(1))])
        }
        Err(error) => panic!("read the fixture's Mutator settings: {error}"),
    };
    settings.insert(key.to_owned(), value);
    seeddesk_atomic_file::write(&path, serde_json::to_vec(&settings).unwrap()).unwrap();
}

#[track_caller]
pub(super) fn write_push_landed_work(shared: &Shared, enabled: bool) {
    update_mutator_settings(
        shared,
        seeddesk_workflow::origin_push::PUSH_LANDED_WORK_SETTING,
        serde_json::Value::Bool(enabled),
    );
}

pub(super) fn weekly_usage(
    used_percent: u32,
    now: u64,
) -> seeddesk_workflow::provider_usage::ProviderUsage {
    let mut usage = seeddesk_workflow::provider_usage::ProviderUsage::default();
    usage.record_reading(
        vec![seeddesk_workflow::provider_usage::UsageWindow {
            label: "weekly".to_owned(),
            scope: None,
            used_percent,
            resets_at_unix_ms: None,
        }],
        now,
    );
    usage
}

#[track_caller]
pub(super) fn enable_repair_providers(shared: &Shared, providers: &[&str]) {
    update_mutator_settings(shared, "enabled_providers", serde_json::json!(providers));
}

#[track_caller]
pub(super) fn enable_every_repair_provider(shared: &Shared) {
    enable_repair_providers(shared, &["codex", "claude", "gemini"]);
}

#[track_caller]
pub(super) fn write_root_code_stop(shared: &Shared, stops: bool) {
    fs::create_dir_all(&shared.paths.shared_state_directory).unwrap();
    seeddesk_atomic_file::write(
        shared
            .paths
            .shared_state_directory
            .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME),
        format!(
            r#"{{"schema":1,"enabled_providers":["codex","claude","gemini"],"root_code_stops_automatic_merges":{stops}}}"#
        ),
    )
    .unwrap();
}

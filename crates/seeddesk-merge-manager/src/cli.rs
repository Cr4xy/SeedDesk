use super::*;

#[derive(Parser)]
#[command(
    version,
    about = "Persistent unprivileged SeedDesk Mutator integration manager"
)]
pub(super) struct Cli {
    #[arg(long)]
    pub(super) repo: Option<PathBuf>,
    #[arg(long)]
    pub(super) state_dir: Option<PathBuf>,
    #[arg(long)]
    pub(super) socket: Option<PathBuf>,
    #[command(subcommand)]
    pub(super) command: Option<CliCommand>,
}

#[derive(Subcommand)]
pub(super) enum CliCommand {
    Serve,
    Status,
    Wake,
    Pause {
        #[arg(long)]
        reason: String,
    },
    Resume,
    ApproveRepair {
        #[arg(long)]
        operation_id: String,
        #[arg(long)]
        repaired_oid: String,
    },
    WithdrawProposal {
        #[arg(long)]
        proposal_id: String,
    },
    /// Stop the build and test now running and start it over, after any
    /// queued proposals merge. `status` names the exact commit and attempt it
    /// is running.
    CancelValidation {
        #[arg(long)]
        oid: String,
        #[arg(long)]
        attempt: u32,
    },
    AdoptCanonical {
        #[arg(long)]
        branch: String,
        #[arg(long)]
        oid: String,
    },
    Shutdown,
    SocketPath,
    OwnerStatus,
    RecoverUnresponsive {
        #[arg(long)]
        expected_owner_json: String,
    },
    /// Retain the complete release output of a successful direct canonical
    /// gate. The canonical build and launch scripts are the only callers and
    /// already hold the exclusive canonical-operation lock.
    RetainCanonicalBuild {
        #[arg(long)]
        expected_head: String,
        #[arg(long)]
        release_directory: Option<PathBuf>,
        /// Keep this runtime as one that was built for the commit without any
        /// gate judging it, unless an accepted build is already kept.
        /// `scripts/canonical-runtime.sh` passes this for
        /// the runtime `run-fast` and Mutator's restart fallback build; every
        /// reader that means acceptance goes on treating a merely built entry as
        /// absent.
        #[arg(long)]
        ungated: bool,
    },
    /// Prove that the retained complete build names the exact clean canonical
    /// commit, so `sudo make run-fast` can install those bytes instead of
    /// rebuilding them, and say which kind of build it is. The launch script
    /// is the only caller, already holds the exclusive canonical-operation
    /// lock, and runs the retained store's own merge-manager binary, whose
    /// embedded build identity must be that same commit.
    ResolveCanonicalBuild {
        #[arg(long)]
        expected_head: String,
    },
}

pub(super) fn run() -> Result<()> {
    let cli = Cli::parse();
    let paths = resolve_paths(
        cli.repo.as_deref(),
        cli.state_dir.as_deref(),
        cli.socket.as_deref(),
    )?;
    match cli.command.unwrap_or(CliCommand::Serve) {
        CliCommand::Serve => {
            #[cfg(not(test))]
            let _ = seeddesk_workflow::component_logs::capture_stderr(
                &paths.git_common_directory,
                "merge-manager",
            );
            if unsafe { libc::geteuid() } == 0 {
                bail!("the merge manager must run as the desktop user, never as root");
            }
            let validation = match harness_validation_command() {
                Some(validation) => validation,
                None => {
                    let runtime_locations =
                        seeddesk_core::locations::RuntimeLocations::from_session_or_host()?;
                    ValidationCommand {
                        prerequisite_program: runtime_locations.resolve(TRUSTED_CONTROLLER_PATH),
                        prerequisite_arguments: vec![
                            OsString::from("preflight"),
                            OsString::from("test"),
                        ],
                        program: PathBuf::from(DEFAULT_VALIDATION_PROGRAM),
                        arguments: vec![OsString::from("test-all")],
                        unsandboxed: false,
                    }
                }
            };
            serve(paths, validation)
        }
        CliCommand::Status => print_response(&paths.socket_path, &ManagerRequest::Snapshot),
        CliCommand::Wake => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::Wake,
            },
        ),
        CliCommand::Pause { reason } => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::Pause { reason },
            },
        ),
        CliCommand::Resume => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::Resume,
            },
        ),
        CliCommand::ApproveRepair {
            operation_id,
            repaired_oid,
        } => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::ApproveRepair {
                    operation_id,
                    expected_repaired_oid: repaired_oid,
                },
            },
        ),
        CliCommand::WithdrawProposal { proposal_id } => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::WithdrawProposal { proposal_id },
            },
        ),
        CliCommand::CancelValidation { oid, attempt } => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::CancelValidation {
                    expected_oid: oid,
                    expected_attempt: attempt,
                },
            },
        ),
        CliCommand::AdoptCanonical { branch, oid } => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::AdoptCanonical {
                    expected_branch: branch,
                    expected_oid: oid,
                },
            },
        ),
        CliCommand::Shutdown => print_response(
            &paths.socket_path,
            &ManagerRequest::Act {
                action: ManagerAction::Shutdown,
            },
        ),
        CliCommand::SocketPath => {
            println!("{}", paths.socket_path.display());
            Ok(())
        }
        CliCommand::OwnerStatus => {
            println!(
                "{}",
                serde_json::to_string(&inspect_instance_owner(&paths.lock_path)?)?
            );
            Ok(())
        }
        CliCommand::RecoverUnresponsive {
            expected_owner_json,
        } => {
            let expected: ManagerOwnerIdentity = serde_json::from_str(&expected_owner_json)
                .context("decode --expected-owner-json")?;
            println!(
                "{}",
                serde_json::to_string(&recover_unresponsive_owner(&paths.lock_path, &expected,)?)?
            );
            Ok(())
        }
        CliCommand::RetainCanonicalBuild {
            expected_head,
            release_directory,
            ungated,
        } => retain_direct_canonical_build(
            &paths,
            &expected_head,
            release_directory.as_deref(),
            ungated,
        ),
        CliCommand::ResolveCanonicalBuild { expected_head } => {
            resolve_direct_canonical_build(&paths, &expected_head)
        }
    }
}

pub(super) fn retain_direct_canonical_build(
    paths: &ManagerPaths,
    expected_head: &str,
    release_directory: Option<&Path>,
    ungated: bool,
) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "canonical build output must be retained by the desktop user, never root"
    );
    ensure!(
        env::var_os("SEEDDESK_CANONICAL_OPERATION_LOCK_HELD").as_deref() == Some(OsStr::new("1")),
        "retaining a canonical build requires the canonical build, launch or runtime-build lock"
    );
    ensure!(
        env::var_os("SEEDDESK_MUTATOR_WORKTREE").is_none(),
        "a Mutator worktree may never retain canonical build evidence"
    );
    let git_directory = git_stdout(&paths.repository_root, ["rev-parse", "--absolute-git-dir"])?;
    ensure!(
        canonical_existing(Path::new(&git_directory))? == paths.git_common_directory,
        "only the primary canonical checkout may retain a direct canonical build"
    );
    validate_commit_oid_syntax(expected_head).context("validate expected canonical build HEAD")?;
    let head = git_stdout(&paths.repository_root, ["rev-parse", "HEAD^{commit}"])?;
    ensure!(
        head == expected_head,
        "canonical checkout moved from expected commit {expected_head} to {head}"
    );
    ensure!(
        worktree_is_clean(&paths.repository_root)?,
        "canonical checkout became dirty before its complete build could be retained"
    );
    ensure!(
        build_id() == expected_head,
        "the retaining merge-manager binary was built as {}, not exact canonical commit {expected_head}", build_id()
    );
    let default_release = paths.repository_root.join("target/release");
    let release = release_directory.unwrap_or(&default_release);
    ensure!(
        release.is_absolute(),
        "--release-directory must be an absolute path"
    );
    // Only a canonical gate calls this without `--ungated`, and what it left
    // behind is one complete generation. A runtime built for the commit with
    // no gate at all records no gate, because none ran.
    let proof = if ungated {
        retain_ungated_canonical_build(&paths.git_common_directory, release, expected_head)
            .context("retain the complete runtime built for this canonical commit")?
    } else {
        retain_canonical_build(
            &paths.git_common_directory,
            release,
            expected_head,
            &GateScope::Full,
        )
        .context("retain successful canonical release output")?
    };
    let message = retained_canonical_build_message(&proof, expected_head, ungated)?;
    // Release reader lease before taking exclusive lock to prune older commits.
    drop(proof);
    let head_after = git_stdout(&paths.repository_root, ["rev-parse", "HEAD^{commit}"])?;
    ensure!(
        head_after == expected_head && worktree_is_clean(&paths.repository_root)?,
        "canonical checkout changed while its complete build was retained"
    );
    prune_canonical_builds(&paths.git_common_directory, expected_head)
        .context("prune superseded canonical builds")?;
    println!("{message}");
    Ok(())
}

/// Check the store's returned proof and describe the bytes it actually kept.
/// Building adds no acceptance and cannot replace an already accepted runtime.
pub(super) fn retained_canonical_build_message(
    proof: &CanonicalBuildProof,
    expected_head: &str,
    ungated: bool,
) -> Result<String> {
    ensure!(
        proof.head_oid() == expected_head,
        "retained canonical build named the wrong commit"
    );
    ensure!(
        ungated || proof.acceptance().is_gated(),
        "the retained canonical build was not accepted by a gate"
    );
    Ok(if !ungated {
        format!("Retained complete canonical build proof for {expected_head}")
    } else if proof.acceptance().is_gated() {
        format!(
            "The accepted complete runtime for {expected_head} is already kept. This build does not replace it."
        )
    } else {
        format!(
            "Kept the complete runtime built for {expected_head}. No gate accepted it, and nothing that requires an accepted build will use it."
        )
    })
}

pub(super) fn resolve_direct_canonical_build(
    paths: &ManagerPaths,
    expected_head: &str,
) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "canonical build evidence must be resolved by the desktop user, never root"
    );
    ensure!(
        env::var_os("SEEDDESK_CANONICAL_OPERATION_LOCK_HELD").as_deref() == Some(OsStr::new("1")),
        "resolving canonical build evidence requires the canonical build or launch lock"
    );
    ensure!(
        env::var_os("SEEDDESK_MUTATOR_WORKTREE").is_none(),
        "a Mutator worktree may never resolve canonical build evidence for a launch"
    );
    let proof = launchable_retained_canonical_build(paths, expected_head, build_id())?;
    // Stdout is parsed by the launch script and must emit only the kind word.
    let (kind, sentence) = if proof.acceptance().is_gated() {
        (
            "gated",
            "The build kept for this commit is the release output its gate accepted.",
        )
    } else {
        (
            "ungated",
            "The build kept for this commit was built for it without a gate; nothing has tested these exact bytes.",
        )
    };
    eprintln!("{sentence}");
    println!("{kind}");
    Ok(())
}

/// The retained build a launch may install for one exact clean canonical
/// commit, whether a gate accepted it or it was only built for that commit.
/// Both are the complete runtime for exactly this source, which is what a
/// launch needs; the caller says which kind it installed.
/// `resolver_build_id` is the embedded identity of the resolving binary
/// itself: the launch script runs the retained store's own merge-manager
/// executable, so it must match the receipt's runtime revision. That normally
/// is the source HEAD; a Markdown-only landing truthfully keeps the earlier
/// runtime identity while accepting the newer source commit.
pub(super) fn launchable_retained_canonical_build(
    paths: &ManagerPaths,
    expected_head: &str,
    resolver_build_id: &str,
) -> Result<CanonicalBuildProof> {
    let git_directory = git_stdout(&paths.repository_root, ["rev-parse", "--absolute-git-dir"])?;
    ensure!(
        canonical_existing(Path::new(&git_directory))? == paths.git_common_directory,
        "only the primary canonical checkout may launch a retained canonical build"
    );
    validate_commit_oid_syntax(expected_head).context("validate expected canonical build HEAD")?;
    let head = git_stdout(&paths.repository_root, ["rev-parse", "HEAD^{commit}"])?;
    ensure!(
        head == expected_head,
        "canonical checkout stands at {head}, not expected commit {expected_head}"
    );
    ensure!(
        worktree_is_clean(&paths.repository_root)?,
        "the canonical checkout has uncommitted changes, so no retained build matches its source"
    );
    let proof = CanonicalBuildProof::open(&paths.git_common_directory, expected_head)?
        .with_context(|| format!("no complete build is kept for commit {expected_head}"))?;
    ensure!(
        proof.head_oid() == expected_head,
        "the retained canonical build named the wrong commit"
    );
    ensure!(
        resolver_build_id == proof.runtime_head_oid(),
        "the resolving merge-manager binary was built as {resolver_build_id}, not retained runtime revision {}",
        proof.runtime_head_oid()
    );
    Ok(proof)
}

/// Names the one program a daemon under a headless test's clock runs in
/// place of both the privileged controller's preflight and the gate. The
/// Mutator's headless harness sets it by this name.
#[cfg(feature = "harness-clock")]
const HARNESS_GATE_VARIABLE: &str = "SEEDDESK_HARNESS_MERGE_MANAGER_GATE";

/// The gate of a daemon a sealed headless test runs beside a Mutator window.
/// Such a test holds no privileged controller (its `/var/lib/seeddesk` is
/// empty) and runs no real gate, so the program [`HARNESS_GATE_VARIABLE`]
/// names stands for both. Only a build with the root library's
/// `harness-clock` feature — a test or fault-injection build — reads it, and
/// only once a harness named its clock in `SEEDDESK_HARNESS_CLOCK`; every
/// other daemon validates with the installed controller and `make`.
#[cfg(feature = "harness-clock")]
pub(super) fn harness_validation_command() -> Option<ValidationCommand> {
    env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE)?;
    let program = PathBuf::from(env::var_os(HARNESS_GATE_VARIABLE)?);
    Some(ValidationCommand {
        prerequisite_program: program.clone(),
        prerequisite_arguments: Vec::new(),
        program,
        arguments: Vec::new(),
        // Sealed test PID namespace lacks sandbox binds (cgroups, gate slots, VM cache).
        unsandboxed: true,
    })
}

#[cfg(not(feature = "harness-clock"))]
pub(super) fn harness_validation_command() -> Option<ValidationCommand> {
    None
}

/// A headless gate fixture models capacity just as it models the controller
/// and compiler. Keep the ordinary admission policy, with a per-daemon
/// observation rather than the incidental size of a sealed temporary mount.
#[cfg(any(test, feature = "harness-clock"))]
fn check_validation_host_storage(paths: &[&Path]) -> io::Result<()> {
    #[cfg(feature = "harness-clock")]
    if let Some(free) = harness_storage_free_bytes(
        harness_validation_command().is_some(),
        env::var_os("SEEDDESK_HARNESS_MERGE_MANAGER_FREE_BYTES").as_deref(),
    )? {
        return seeddesk_workflow::gate_checkpoint::check_host_storage_with(paths, |_| Ok(free));
    }
    seeddesk_workflow::gate_checkpoint::check_host_storage(paths)
}

#[cfg(feature = "harness-clock")]
pub(super) fn harness_storage_free_bytes(
    harness_gate: bool,
    supplied: Option<&OsStr>,
) -> io::Result<Option<u64>> {
    // Ignore capacity override unless harness gate is active so fault builds still probe native
    // storage.
    if !harness_gate {
        return Ok(None);
    }
    supplied
        .map(|value| {
            value
                .to_str()
                .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the headless merge-manager fixture's free bytes must be an unsigned integer",
                    )
                })
        })
        .transpose()
}

pub(super) fn resolve_paths(
    repository: Option<&Path>,
    state_directory: Option<&Path>,
    socket: Option<&Path>,
) -> Result<ManagerPaths> {
    let requested_repository = match repository {
        Some(path) => path.to_path_buf(),
        None => env::var_os("SEEDDESK_PROJECT_ROOT")
            .map(PathBuf::from)
            .map_or_else(env::current_dir, Ok)?,
    };
    if !requested_repository.is_absolute() {
        bail!("--repo must be an absolute path");
    }
    let root_output = run_git(&requested_repository, ["rev-parse", "--show-toplevel"])?;
    require_git_success(&root_output, "resolve repository root")?;
    let repository_root = canonical_existing(Path::new(root_output.stdout.trim()))?;

    let common_output = run_git(&repository_root, ["rev-parse", "--git-common-dir"])?;
    require_git_success(&common_output, "resolve Git common directory")?;
    let reported_common = PathBuf::from(common_output.stdout.trim());
    let common = if reported_common.is_absolute() {
        reported_common
    } else {
        repository_root.join(reported_common)
    };
    let git_common_directory = canonical_existing(&common)?;
    let fixed_manager_directory = git_common_directory.join("seeddesk");
    fs::create_dir_all(&fixed_manager_directory).with_context(|| {
        format!(
            "create fixed manager lock directory {}",
            fixed_manager_directory.display()
        )
    })?;
    require_owned_real_directory(&fixed_manager_directory, "fixed manager lock directory")?;

    let state_directory = state_directory.map_or_else(
        || git_common_directory.join(DEFAULT_STATE_SUBDIRECTORY),
        Path::to_path_buf,
    );
    if !state_directory.is_absolute() {
        bail!("--state-dir must be an absolute path");
    }
    fs::create_dir_all(&state_directory).with_context(|| {
        format!(
            "create manager state directory {}",
            state_directory.display()
        )
    })?;
    require_owned_real_directory(&state_directory, "manager state directory")?;
    fs::set_permissions(&state_directory, fs::Permissions::from_mode(0o700)).with_context(
        || {
            format!(
                "restrict manager state directory {}",
                state_directory.display()
            )
        },
    )?;
    let state_directory = canonical_existing(&state_directory)?;

    let mut control_name = state_directory
        .file_name()
        .context("manager state directory must have a name")?
        .to_os_string();
    control_name.push(CONTROL_DIRECTORY_SUFFIX);
    let control_directory = state_directory.with_file_name(control_name);
    fs::create_dir_all(&control_directory).with_context(|| {
        format!(
            "create manager control directory {}",
            control_directory.display()
        )
    })?;
    require_owned_real_directory(&control_directory, "manager control directory")?;
    fs::set_permissions(&control_directory, fs::Permissions::from_mode(0o700)).with_context(
        || {
            format!(
                "restrict manager control directory {}",
                control_directory.display()
            )
        },
    )?;

    let socket_path = socket.map_or_else(
        || control_directory.join(SOCKET_FILE_NAME),
        Path::to_path_buf,
    );
    if !socket_path.is_absolute() {
        bail!("--socket must be an absolute path");
    }

    Ok(ManagerPaths {
        repository_root,
        git_common_directory: git_common_directory.clone(),
        shared_state_directory: fixed_manager_directory.clone(),
        state_path: state_directory.join(STATE_FILE_NAME),
        event_path: state_directory.join(EVENT_FILE_NAME),
        archive_path: state_directory.join(ARCHIVE_FILE_NAME),
        lock_path: fixed_manager_directory.join(LOCK_FILE_NAME),
        canonical_operation_lock_path: fixed_manager_directory
            .join(CANONICAL_OPERATION_LOCK_FILE_NAME),
        scratch_worktree: recorded_integration_worktree(&state_directory, &git_common_directory)?,
        validation_directory: state_directory.join(VALIDATION_DIRECTORY_NAME),
        // A test's lock is its own: none may wait on, or take, the host's.
        launch_operation_lock_path: if cfg!(test) {
            state_directory.join("launch-operation.lock")
        } else {
            PathBuf::from(LAUNCH_OPERATION_LOCK_PATH)
        },
        asset_repositories: asset_repository_locations(),
        private_terms: private_terms_configuration(),
        dependency_approvals_home: resolve_dependency_approvals_home(),
        state_directory,
        control_directory,
        socket_path,
    })
}

pub(super) fn canonical_existing(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).with_context(|| format!("canonicalize {}", path.display()))
}

pub(super) fn print_response(socket_path: &Path, request: &ManagerRequest) -> Result<()> {
    let mut stream = connect_unix_with_timeout(socket_path, CLIENT_IO_TIMEOUT)
        .with_context(|| format!("connect to merge manager at {}", socket_path.display()))?;
    stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT))?;
    serde_json::to_writer(&mut stream, request).context("encode merge-manager request")?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    if !line.ends_with('\n') {
        bail!("merge-manager response was not newline terminated");
    }
    let response: ManagerResponse =
        serde_json::from_str(&line).context("decode merge-manager response")?;
    if !matches!(response, ManagerResponse::Snapshot { .. })
        && line.len() > MAX_MERGE_MANAGER_MESSAGE_BYTES
    {
        bail!("merge-manager response exceeded its protocol limit");
    }
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

pub(super) fn serve(mut paths: ManagerPaths, validation_command: ValidationCommand) -> Result<()> {
    if !validation_command.prerequisite_program.is_absolute()
        || !validation_command.prerequisite_program.is_file()
    {
        bail!(
            "validation prerequisite program {} must be an absolute regular file",
            validation_command.prerequisite_program.display()
        );
    }
    if !validation_command.program.is_absolute() || !validation_command.program.is_file() {
        bail!(
            "validation program {} must be an absolute regular file",
            validation_command.program.display()
        );
    }
    let _instance_lock = lock_instance(&paths.lock_path, &paths.socket_path)?;
    retire_socket_among_records(&paths)?;
    prepare_socket_path(&paths.socket_path)?;
    fs::create_dir_all(&paths.validation_directory).with_context(|| {
        format!(
            "create validation directory {}",
            paths.validation_directory.display()
        )
    })?;
    fs::set_permissions(
        &paths.validation_directory,
        fs::Permissions::from_mode(0o700),
    )?;
    let listener = seeddesk_core::unix_socket::bind(&paths.socket_path)
        .with_context(|| format!("bind manager socket {}", paths.socket_path.display()))?;
    fs::set_permissions(&paths.socket_path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;

    let mut persistent = load_or_initialize_state(&paths)?;
    prepare_integration_storage(&mut paths, &mut persistent)?;
    let events = EventHistory::load(&paths.event_path)?;
    if let Some(newest) = events.newest_id() {
        persistent.next_event_id = persistent.next_event_id.max(newest.saturating_add(1));
    }
    recover_interrupted_phase(&mut persistent);

    let restored_dependency_approval = restored_dependency_approval_from_decline(&persistent);
    let now = unix_millis();
    let shared = Arc::new(Shared {
        paths,
        validation_command,
        #[cfg(any(test, feature = "harness-clock"))]
        check_host_storage: check_validation_host_storage,
        pick_repair_model: seeddesk_workflow::repair_model_choice::random_index,
        manager_pid: std::process::id(),
        boot_id: Uuid::new_v4().to_string(),
        state: Arc::new(Mutex::new(RuntimeState {
            persistent,
            events,
            reconcile_generation: 1,
            next_reconcile_unix_ms: now,
            shutdown: false,
            activity: None,
            cancel_validation: None,
            dependency_approval: restored_dependency_approval,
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
        #[cfg(test)]
        dependency_judge: None,
    });
    let proposal_references_ready = match synchronize_proposal_references(&shared) {
        Ok(()) => true,
        Err(error) => {
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "proposal retention references could not be reconciled during startup: {error:#}; retrying automatically"
                )),
            })?;
            false
        }
    };
    let scratch_ready = proposal_references_ready && recover_startup_scratch(&shared)?;
    if scratch_ready {
        if let Err(error) = recover_interrupted_git_transaction(&shared) {
            // Runtime reconciliation repeats the same durable recovery. A
            // surviving Git/index/ref lock must not prevent the manager daemon
            // from starting and observing its own retained transaction.
            shared.record_event(ManagerEventKind::Waiting {
                reason: bounded(&format!(
                    "startup transaction recovery is temporarily unavailable: {error:#}; retrying automatically"
                )),
            })?;
        }
    } else if !proposal_references_ready {
        // The precise proposal-reference error was recorded above. The
        // ordinary worker loop retries it before touching scratch state.
    } else {
        // Runtime reconciliation repeats the same durable recovery. A
        // foreign, missing, or temporarily uninspectable scratch must never be
        // passed to transaction recovery after the identity guard declined it.
        shared.record_event(ManagerEventKind::Waiting {
            reason:
                "startup transaction recovery is waiting for the manager scratch identity guard"
                    .to_owned(),
        })?;
    }
    prune_manager_output_logs(&shared)?;
    shared.record_event(ManagerEventKind::Started)?;
    shared.persist()?;

    let termination_requested = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGTERM, Arc::clone(&termination_requested))?;
    signal_hook::flag::register(SIGINT, Arc::clone(&termination_requested))?;
    // Self-pipe wakes the wait loop; termination_requested flag drives the exit check.
    let (termination_signalled, termination_signal) = UnixStream::pair()?;
    signal_hook::low_level::pipe::register(SIGTERM, termination_signal.try_clone()?)?;
    signal_hook::low_level::pipe::register(SIGINT, termination_signal)?;
    let shutdown_woken = shared.supervision.subscribe()?;

    let worker_shared = Arc::clone(&shared);
    let mut worker = Some(seeddesk_wait::spawn(
        thread::Builder::new().name("seeddesk-merge-manager-worker".to_owned()),
        move || worker_loop(worker_shared),
    )?);

    let maintenance_shared = Arc::clone(&shared);
    let maintenance = thread::Builder::new()
        .name("seeddesk-diagnostic-cleanup".to_owned())
        .spawn(move || diagnostic_cleanup::maintenance_loop(maintenance_shared))?;

    let standing_shared = Arc::clone(&shared);
    let standing = thread::Builder::new()
        .name("seeddesk-crate-standing-refresh".to_owned())
        .spawn(move || dependency_judge::standing_refresh_loop(standing_shared))?;

    let push_shared = Arc::clone(&shared);
    let pushes = thread::Builder::new()
        .name("seeddesk-canonical-push".to_owned())
        .spawn(move || canonical_push::push_loop(push_shared))?;

    println!("socket_path={}", shared.paths.socket_path.display());
    while !termination_requested.load(Ordering::Relaxed) && !shared.is_shutdown()? {
        if worker
            .as_ref()
            .is_some_and(seeddesk_wait::Thread::is_finished)
        {
            let result = worker
                .take()
                .expect("finished worker handle disappeared")
                .join()
                .map_err(|_| anyhow!("merge-manager worker panicked"))?;
            let _ = fs::remove_file(&shared.paths.socket_path);
            return match result {
                Ok(()) => Err(anyhow!(
                    "merge-manager worker exited while the daemon was still serving"
                )),
                Err(error) => Err(error).context("merge-manager worker failed"),
            };
        }
        match listener.accept() {
            Ok((mut stream, _address)) => {
                let client_shared = Arc::clone(&shared);
                let Some(reservation) = reserve_client(&client_shared) else {
                    let _ = stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT));
                    let _ = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT));
                    let _ = write_response(
                        &mut stream,
                        &ManagerResponse::Error {
                            message: MERGE_MANAGER_CAPACITY_ERROR_MESSAGE.to_owned(),
                        },
                    );
                    continue;
                };
                thread::Builder::new()
                    .name("seeddesk-merge-manager-client".to_owned())
                    .spawn(move || {
                        let _reservation = reservation;
                        if let Err(error) = handle_client(client_shared, stream) {
                            eprintln!("merge-manager client failed: {error:#}");
                        }
                    })?;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let worker = worker
                    .as_ref()
                    .expect("the worker is joined only when the daemon stops serving");
                seeddesk_wait::first_ready(
                    &[
                        (listener.as_fd(), seeddesk_wait::Interest::Readable),
                        (
                            termination_signalled.as_fd(),
                            seeddesk_wait::Interest::Readable,
                        ),
                        (shutdown_woken.as_fd(), seeddesk_wait::Interest::Readable),
                        (worker.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &seeddesk_wait::Forever,
                )
                .context("wait for a merge-manager client")?;
                shutdown_woken.clear()?;
            }
            Err(error) => return Err(error).context("accept merge-manager client"),
        }
    }

    shared.request_shutdown()?;
    worker
        .take()
        .expect("worker handle disappeared before shutdown")
        .join()
        .map_err(|_| anyhow!("merge-manager worker panicked"))??;
    maintenance
        .join()
        .map_err(|_| anyhow!("diagnostic cleanup scheduler panicked"))?;
    standing
        .join()
        .map_err(|_| anyhow!("crate standing refresh scheduler panicked"))?;
    pushes
        .join()
        .map_err(|_| anyhow!("canonical push worker panicked"))?;
    shared.record_event(ManagerEventKind::Stopped)?;
    let _ = fs::remove_file(&shared.paths.socket_path);
    Ok(())
}

//! Build-broker startup, sockets, connections, and portal services.

use crate::diagnostic_line;
use crate::diagnostic_portal_loop;
use crate::events::mpsc::{self, TryRecvError};
use crate::gate::artifacts::receipts::{
    clear_protected_build, clear_vm_lab_bundle, restore_protected_build, restore_vm_lab_bundle,
};
use crate::gate::broker::operation::{
    run_brokered_build, run_brokered_test_all_profile, run_brokered_vm_lab_build,
};
use crate::gate::broker::state::{
    ActiveBrokerBuild, BrokerBuildState, BuildBrokerAccess, BuildBrokerExecution, ChatBuildBroker,
    GateLifecycleEvent, RunningGate,
};
use crate::gate::output_log::GateLogResult;
use crate::gate::protocol::{
    authenticate_build_broker_request, authenticate_offer_request, authenticate_scheduler_query,
    unix_peer_uid, write_build_frame, AuthenticatedBuildRequest, BuildRequestKind, OfferFormat,
    BUILD_BROKER_FRAME_MAX_BYTES, BUILD_BROKER_IO_CHUNK_BYTES, BUILD_BROKER_REQUEST_MAX_BYTES,
    BUILD_BROKER_REQUEST_TIMEOUT, BUILD_BROKER_STREAM_TIMEOUT, BUILD_FRAME_ERROR,
    BUILD_FRAME_STATUS, BUILD_FRAME_STDOUT,
};
use crate::picture_portal_loop;
use crate::prepare_chat_portal_loop;
use crate::vm_bridge;
use crate::vm_controller;
use crate::ChatStore;
use crate::ChatWorkspace;
use crate::DiagnosticPortalRequest;
use crate::PicturePortalRequest;
use crate::PrepareChatPortalRequest;
use crate::{serve_soak_portal, SoakController, SOAK_SOCKET_NAME};
use anyhow::{bail, ensure, Context, Result};
use std::os::fd::AsFd;
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

pub const MAX_DIAGNOSTIC_PORTAL_CONNECTIONS: usize = 4;

pub const PREPARE_CHAT_SOCKET_NAME: &str = "p.sock";
pub const PICTURE_PORTAL_SOCKET_NAME: &str = "i.sock";
pub const MAX_PICTURE_PORTAL_CONNECTIONS: usize = 2;
/// One agent may hold one unanswered request at a time. The second connection
/// exists so a client that asks while a card already stands is answered and
/// closed instead of waiting on an accept that cannot be served.
pub const MAX_PREPARE_CHAT_PORTAL_CONNECTIONS: usize = 2;
pub const BUILD_BROKER_SOCKET_NAME: &str = "b.sock";
pub const BUILD_BROKER_CLIENT_NAME: &str = "b-client";
pub const DIAGNOSTIC_PORTAL_SOCKET_NAME: &str = "d.sock";
impl ChatBuildBroker {
    #[cfg(any(test, feature = "test-support"))]
    pub fn start(workspace: &ChatWorkspace, chat_id: u64) -> Result<Self> {
        Self::start_inner(
            workspace,
            chat_id,
            None,
            crate::prepare_chat_consent_lifetime(),
        )
    }

    pub fn start_fenced(
        workspace: &ChatWorkspace,
        chat_id: u64,
        store: &ChatStore,
    ) -> Result<Self> {
        Self::start_inner(
            workspace,
            chat_id,
            Some(store.clone()),
            crate::prepare_chat_consent_lifetime(),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn start_fenced_with_prepare_chat_lifetime(
        workspace: &ChatWorkspace,
        chat_id: u64,
        store: &ChatStore,
        prepare_chat_consent_lifetime: Duration,
    ) -> Result<Self> {
        Self::start_inner(
            workspace,
            chat_id,
            Some(store.clone()),
            prepare_chat_consent_lifetime,
        )
    }

    fn start_inner(
        workspace: &ChatWorkspace,
        chat_id: u64,
        process_store: Option<ChatStore>,
        prepare_chat_consent_lifetime: Duration,
    ) -> Result<Self> {
        workspace.validate_git_topology()?;
        let stop = Arc::new(seeddesk_wait::Flag::new().context("make the build broker's stop")?);
        let (diagnostic_sender, diagnostic_requests) =
            seeddesk_wait::sync_channel(MAX_DIAGNOSTIC_PORTAL_CONNECTIONS)
                .context("prepare the diagnostic portal's requests")?;
        let (prepare_chat_sender, prepare_chat_requests) =
            seeddesk_wait::sync_channel(MAX_PREPARE_CHAT_PORTAL_CONNECTIONS)
                .context("prepare the prepare-chat portal's requests")?;
        let (picture_sender, picture_requests) =
            seeddesk_wait::sync_channel(MAX_PICTURE_PORTAL_CONNECTIONS)
                .context("prepare the picture portal's requests")?;
        let role_store = process_store
            .clone()
            .map_or_else(|| ChatStore::open(&workspace.canonical_root), Ok)?;
        let quarantine_role =
            crate::coordination::tool_roles(&role_store, &workspace.identity).quarantine;
        let wishlist_gateway = crate::harness_wishlist::tools::Gateway {
            shared_directory: crate::shared_seeddesk_state_directory(
                &workspace.common_git_directory,
            )?,
            chat: workspace.identity.clone(),
        };
        let mut restored_build = match restore_protected_build(workspace) {
            Ok(restored) => restored,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "Mutator chat {chat_id} discarded an invalid durable build proof: {error:#}\n"
                ));
                if let Err(clear_error) = clear_protected_build(workspace) {
                    let _ = diagnostic_line(format!(
                        "Mutator chat {chat_id} could not clear its invalid durable build proof: {clear_error:#}\n"
                    ));
                }
                None
            }
        };
        // Creation normally imports canonical proof first; this retry repairs untouched chats
        // created before the proof existed or after a host restart made that exact base available.
        if restored_build.is_none() {
            workspace.inherit_canonical_build_if_eligible();
            restored_build = match restore_protected_build(workspace) {
                Ok(restored) => restored,
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "Mutator chat {chat_id} could not restore an inherited canonical build proof: {error:#}\n"
                    ));
                    if let Err(clear_error) = clear_protected_build(workspace) {
                        let _ = diagnostic_line(format!(
                            "Mutator chat {chat_id} could not clear its failed inherited build proof: {clear_error:#}\n"
                        ));
                    }
                    None
                }
            };
        }
        let restored_lab = match restore_vm_lab_bundle(workspace) {
            Ok(restored) => restored,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "Mutator chat {chat_id} discarded an invalid VM lab bundle: {error:#}\n"
                ));
                if let Err(clear_error) = clear_vm_lab_bundle(workspace) {
                    let _ = diagnostic_line(format!(
                        "Mutator chat {chat_id} could not clear its invalid VM lab bundle: {clear_error:#}\n"
                    ));
                }
                None
            }
        };
        let private_git_directory = &workspace.private_git_directory;
        let socket_path = private_git_directory.join(BUILD_BROKER_SOCKET_NAME);
        let diagnostic_socket_path = private_git_directory.join(DIAGNOSTIC_PORTAL_SOCKET_NAME);
        let soak_socket_path = private_git_directory.join(SOAK_SOCKET_NAME);
        let prepare_chat_socket_path = private_git_directory.join(PREPARE_CHAT_SOCKET_NAME);
        let picture_socket_path = private_git_directory.join(PICTURE_PORTAL_SOCKET_NAME);
        let vm_socket_path = private_git_directory.join(vm_bridge::VM_PORTAL_SOCKET_NAME);
        let client_path = private_git_directory.join(BUILD_BROKER_CLIENT_NAME);
        let client_source = private_git_directory.join("b-source");
        prepare_private_broker_path(&socket_path, true)?;
        prepare_private_broker_path(&diagnostic_socket_path, true)?;
        prepare_private_broker_path(&soak_socket_path, true)?;
        prepare_private_broker_path(&prepare_chat_socket_path, true)?;
        prepare_private_broker_path(&picture_socket_path, true)?;
        prepare_private_broker_path(&vm_socket_path, true)?;
        prepare_private_broker_path(&client_path, false)?;
        prepare_private_broker_path(&client_source, false)?;

        // Only empty mountpoints are private to the chat. Every sandbox binds
        // the pinned running executable read-only over these names.
        for path in [&client_source, &client_path] {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o500)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)
                .with_context(|| format!("create private client mountpoint {}", path.display()))?;
        }

        let listener = match seeddesk_core::unix_socket::bind(&socket_path) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = fs::remove_file(&client_path);
                let _ = fs::remove_file(&client_source);
                return Err(error).with_context(|| {
                    format!(
                        "bind private Mutator build broker {}",
                        socket_path.display()
                    )
                });
            }
        };
        if let Err(error) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(&client_path);
            let _ = fs::remove_file(&client_source);
            return Err(error).with_context(|| {
                format!(
                    "restrict private Mutator build broker {}",
                    socket_path.display()
                )
            });
        }
        if let Err(error) = listener.set_nonblocking(true) {
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(&client_path);
            let _ = fs::remove_file(&client_source);
            return Err(error).context("make Mutator build broker listener nonblocking");
        }

        let diagnostic_listener = match seeddesk_core::unix_socket::bind(&diagnostic_socket_path) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&client_path);
                let _ = fs::remove_file(&client_source);
                return Err(error).with_context(|| {
                    format!(
                        "bind private Mutator diagnostic portal {}",
                        diagnostic_socket_path.display()
                    )
                });
            }
        };
        if let Err(error) =
            fs::set_permissions(&diagnostic_socket_path, fs::Permissions::from_mode(0o600))
        {
            let _ = fs::remove_file(&diagnostic_socket_path);
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(&client_path);
            let _ = fs::remove_file(&client_source);
            return Err(error).context("restrict private Mutator diagnostic portal");
        }
        if let Err(error) = diagnostic_listener.set_nonblocking(true) {
            let _ = fs::remove_file(&diagnostic_socket_path);
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(&client_path);
            let _ = fs::remove_file(&client_source);
            return Err(error).context("make Mutator diagnostic portal listener nonblocking");
        }

        let soak_listener = match seeddesk_core::unix_socket::bind(&soak_socket_path) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = fs::remove_file(&diagnostic_socket_path);
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&client_path);
                let _ = fs::remove_file(&client_source);
                return Err(error).with_context(|| {
                    format!(
                        "bind private Mutator flake-soak portal {}",
                        soak_socket_path.display()
                    )
                });
            }
        };
        if let Err(error) =
            fs::set_permissions(&soak_socket_path, fs::Permissions::from_mode(0o600))
        {
            let _ = fs::remove_file(&soak_socket_path);
            let _ = fs::remove_file(&diagnostic_socket_path);
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(&client_path);
            let _ = fs::remove_file(&client_source);
            return Err(error).context("restrict private Mutator flake-soak portal");
        }
        if let Err(error) = soak_listener.set_nonblocking(true) {
            let _ = fs::remove_file(&soak_socket_path);
            let _ = fs::remove_file(&diagnostic_socket_path);
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(&client_path);
            let _ = fs::remove_file(&client_source);
            return Err(error).context("make Mutator flake-soak portal listener nonblocking");
        }

        let unbind_started_endpoints = || {
            let _ = fs::remove_file(&vm_socket_path);
            let _ = fs::remove_file(&picture_socket_path);
            let _ = fs::remove_file(&prepare_chat_socket_path);
            let _ = fs::remove_file(&diagnostic_socket_path);
            let _ = fs::remove_file(&soak_socket_path);
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(&client_path);
            let _ = fs::remove_file(&client_source);
        };
        let prepare_chat_listener =
            match seeddesk_core::unix_socket::bind(&prepare_chat_socket_path) {
                Ok(listener) => listener,
                Err(error) => {
                    unbind_started_endpoints();
                    return Err(error).with_context(|| {
                        format!(
                            "bind private Mutator prepare-chat portal {}",
                            prepare_chat_socket_path.display()
                        )
                    });
                }
            };
        if let Err(error) =
            fs::set_permissions(&prepare_chat_socket_path, fs::Permissions::from_mode(0o600))
        {
            unbind_started_endpoints();
            return Err(error).context("restrict private Mutator prepare-chat portal");
        }
        if let Err(error) = prepare_chat_listener.set_nonblocking(true) {
            unbind_started_endpoints();
            return Err(error).context("make Mutator prepare-chat portal listener nonblocking");
        }

        let picture_listener = match seeddesk_core::unix_socket::bind(&picture_socket_path) {
            Ok(listener) => listener,
            Err(error) => {
                unbind_started_endpoints();
                return Err(error).with_context(|| {
                    format!(
                        "bind private Mutator picture portal {}",
                        picture_socket_path.display()
                    )
                });
            }
        };
        if let Err(error) =
            fs::set_permissions(&picture_socket_path, fs::Permissions::from_mode(0o600))
        {
            unbind_started_endpoints();
            return Err(error).context("restrict private Mutator picture portal");
        }
        if let Err(error) = picture_listener.set_nonblocking(true) {
            unbind_started_endpoints();
            return Err(error).context("make Mutator picture portal listener nonblocking");
        }

        let vm_listener = match seeddesk_core::unix_socket::bind(&vm_socket_path) {
            Ok(listener) => listener,
            Err(error) => {
                unbind_started_endpoints();
                return Err(error).with_context(|| {
                    format!(
                        "bind private Mutator VM portal {}",
                        vm_socket_path.display()
                    )
                });
            }
        };
        if let Err(error) = fs::set_permissions(&vm_socket_path, fs::Permissions::from_mode(0o600))
        {
            unbind_started_endpoints();
            return Err(error).context("restrict private Mutator VM portal");
        }
        if let Err(error) = vm_listener.set_nonblocking(true) {
            unbind_started_endpoints();
            return Err(error).context("make Mutator VM portal listener nonblocking");
        }

        let credential = uuid::Uuid::new_v4().simple().to_string();
        let diagnostic_credential = uuid::Uuid::new_v4().simple().to_string();
        let soak_credential = uuid::Uuid::new_v4().simple().to_string();
        let prepare_chat_credential = uuid::Uuid::new_v4().simple().to_string();
        let picture_credential = uuid::Uuid::new_v4().simple().to_string();
        let vm_credential = uuid::Uuid::new_v4().simple().to_string();
        let active_builds = Arc::new(AtomicUsize::new(0));
        let soak_controller =
            match SoakController::open(workspace.clone(), chat_id, Arc::clone(&active_builds)) {
                Ok(controller) => controller,
                Err(error) => {
                    unbind_started_endpoints();
                    return Err(error)
                        .context("restore this chat's Full Repository flake-soak controller");
                }
            };
        let access = BuildBrokerAccess {
            socket_path: socket_path.clone(),
            credential: credential.clone(),
            diagnostic_socket_path: diagnostic_socket_path.clone(),
            diagnostic_credential: diagnostic_credential.clone(),
            soak_socket_path: soak_socket_path.clone(),
            soak_credential: soak_credential.clone(),
            prepare_chat_socket_path: prepare_chat_socket_path.clone(),
            prepare_chat_credential: prepare_chat_credential.clone(),
            picture_socket_path: picture_socket_path.clone(),
            picture_credential: picture_credential.clone(),
            vm_socket_path: vm_socket_path.clone(),
            vm_credential: vm_credential.clone(),
            client_source,
            client_path,
        };
        let build_state = Arc::new(Mutex::new(match restored_build {
            Some((attestation, protected_artifacts)) => BrokerBuildState {
                revision: 1,
                attestation: Some(attestation),
                protected_artifacts: Some(protected_artifacts),
                lab_bundle: restored_lab,
                gate_lifecycle: VecDeque::new(),
                // Restored proofs only represent finished gates: no attempt is running across a
                // restart, and per-turn gate failure counts belong to the process that watched
                // those gates fail.
                active: None,
                last_finished: None,
                parked_finished: VecDeque::new(),
                owed_completion: None,
                parked_turn_finishing: false,
                failed_gates: 0,
            },
            None => BrokerBuildState {
                lab_bundle: restored_lab,
                ..BrokerBuildState::default()
            },
        }));
        let thread_build_state = Arc::clone(&build_state);
        let thread_stop = Arc::clone(&stop);
        let thread_active_builds = Arc::clone(&active_builds);
        let (unattended_gates, unattended_gate_requests) =
            seeddesk_wait::sync_channel(MAX_PENDING_UNATTENDED_GATES)
                .context("open the build broker's queue of unattended gates")?;
        let shared_workspace = Arc::new(Mutex::new(workspace.clone()));
        let execution = BuildBrokerExecution {
            workspace: Arc::clone(&shared_workspace),
            chat_id,
            process_store,
        };
        let thread = match thread::Builder::new()
            .name(format!("mutator-build-{chat_id}"))
            .spawn(move || {
                build_broker_loop(
                    listener,
                    unattended_gate_requests,
                    execution,
                    credential,
                    thread_build_state,
                    thread_active_builds,
                    thread_stop,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&diagnostic_socket_path);
                let _ = fs::remove_file(&soak_socket_path);
                let _ = fs::remove_file(&prepare_chat_socket_path);
                let _ = fs::remove_file(&picture_socket_path);
                let _ = fs::remove_file(&vm_socket_path);
                let _ = fs::remove_file(&access.client_path);
                let _ = fs::remove_file(&access.client_source);
                return Err(error).context("start private Mutator build broker");
            }
        };
        let diagnostic_stop = Arc::clone(&stop);
        let diagnostic_workspace = workspace.clone();
        let diagnostic_thread = match thread::Builder::new()
            .name(format!("mutator-diagnostics-{chat_id}"))
            .spawn(move || {
                diagnostic_portal_loop(
                    diagnostic_listener,
                    diagnostic_workspace,
                    diagnostic_credential,
                    diagnostic_sender,
                    diagnostic_stop,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                stop.raise();
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&diagnostic_socket_path);
                let _ = fs::remove_file(&soak_socket_path);
                let _ = fs::remove_file(&prepare_chat_socket_path);
                let _ = fs::remove_file(&picture_socket_path);
                let _ = fs::remove_file(&vm_socket_path);
                let _ = thread.join();
                let _ = fs::remove_file(&access.client_path);
                let _ = fs::remove_file(&access.client_source);
                return Err(error).context("start private Mutator diagnostic portal");
            }
        };
        let prepare_chat_stop = Arc::clone(&stop);
        let prepare_chat_thread = match thread::Builder::new()
            .name(format!("mutator-prepare-chat-{chat_id}"))
            .spawn(move || {
                prepare_chat_portal_loop(
                    prepare_chat_listener,
                    prepare_chat_credential,
                    prepare_chat_sender,
                    prepare_chat_stop,
                    prepare_chat_consent_lifetime,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                stop.raise();
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&diagnostic_socket_path);
                let _ = fs::remove_file(&soak_socket_path);
                let _ = fs::remove_file(&prepare_chat_socket_path);
                let _ = fs::remove_file(&picture_socket_path);
                let _ = fs::remove_file(&vm_socket_path);
                let _ = thread.join();
                let _ = diagnostic_thread.join();
                let _ = fs::remove_file(&access.client_path);
                let _ = fs::remove_file(&access.client_source);
                return Err(error).context("start private Mutator prepare-chat portal");
            }
        };
        let picture_stop = Arc::clone(&stop);
        let picture_thread = match thread::Builder::new()
            .name(format!("mutator-picture-{chat_id}"))
            .spawn(move || {
                picture_portal_loop(
                    picture_listener,
                    picture_credential,
                    picture_sender,
                    picture_stop,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                stop.raise();
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&diagnostic_socket_path);
                let _ = fs::remove_file(&soak_socket_path);
                let _ = fs::remove_file(&prepare_chat_socket_path);
                let _ = fs::remove_file(&picture_socket_path);
                let _ = fs::remove_file(&vm_socket_path);
                let _ = thread.join();
                let _ = diagnostic_thread.join();
                let _ = prepare_chat_thread.join();
                let _ = fs::remove_file(&access.client_path);
                let _ = fs::remove_file(&access.client_source);
                return Err(error).context("start private Mutator picture portal");
            }
        };
        let soak_stop = Arc::clone(&stop);
        let soak_portal_controller = Arc::clone(&soak_controller);
        let soak_thread = match thread::Builder::new()
            .name(format!("mutator-soak-portal-{chat_id}"))
            .spawn(move || {
                serve_soak_portal(
                    soak_listener,
                    soak_credential,
                    soak_portal_controller,
                    soak_stop,
                );
            }) {
            Ok(thread) => thread,
            Err(error) => {
                stop.raise();
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&diagnostic_socket_path);
                let _ = fs::remove_file(&soak_socket_path);
                let _ = fs::remove_file(&prepare_chat_socket_path);
                let _ = fs::remove_file(&picture_socket_path);
                let _ = fs::remove_file(&vm_socket_path);
                let _ = thread.join();
                let _ = diagnostic_thread.join();
                let _ = prepare_chat_thread.join();
                let _ = picture_thread.join();
                let _ = fs::remove_file(&access.client_path);
                let _ = fs::remove_file(&access.client_source);
                return Err(error).context("start private Mutator flake-soak portal");
            }
        };
        let parked_turn_finishing = Arc::new(AtomicBool::new(false));
        let mut vm_gateway = vm_controller::VmGateway::new();
        vm_gateway.parked_turn_finishing = Arc::clone(&parked_turn_finishing);
        vm_gateway.quarantine_guard = Some((role_store, workspace.identity.clone()));
        vm_gateway.harness_wishlist = Some(wishlist_gateway);
        vm_gateway.flake_declarations = Some(Arc::new(
            crate::flake_declaration::FlakeDeclarations::default(),
        ));
        vm_gateway.worktree_openings = Some(Arc::new(
            crate::worktree_opening::WorktreeOpenings::default(),
        ));
        vm_gateway.landing_parks = Some(Arc::new(crate::landing_wait::LandingParks::default()));
        vm_gateway.restart_parks = Some(Arc::new(crate::restart_wait::RestartParks::default()));
        vm_gateway.release_check_parks = Some(Arc::new(
            crate::release_check_wait::ReleaseCheckParks::default(),
        ));
        vm_gateway.question_tools =
            Some(Arc::new(crate::question_routing::QuestionTools::default()));
        // All worktrees provision VM images through canonical_root/tests/vm/cache; this worktree's
        // own mount point is empty outside a gate sandbox, so GateInspector reads builder status
        // from canonical.
        let mut gate_inspector = crate::gate::GateInspector::new(
            Arc::clone(&build_state),
            Some(workspace.canonical_root.join("tests/vm/cache")),
        )
        .with_worktree(workspace.path.clone())
        .with_workspace(Arc::clone(&shared_workspace));
        if let Ok(shared) = crate::shared_seeddesk_state_directory(&workspace.common_git_directory)
        {
            gate_inspector = gate_inspector
                .with_remote_runs(
                    seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&shared),
                    workspace.identity.clone(),
                )
                .with_output_logs(shared, workspace.identity.clone());
        }
        vm_gateway.gate_inspector = Some(Arc::new(gate_inspector));
        vm_gateway.remote_runs = Some(crate::remote_runs::Gateway {
            socket: seeddesk_workflow::sdscheduler_ipc::repo_socket_path(
                &crate::shared_seeddesk_state_directory(&workspace.common_git_directory)?,
            ),
            chat: workspace.identity.clone(),
            worktree: workspace.path.clone(),
            directory: workspace.directory.clone(),
        });
        if let Some(role) = quarantine_role {
            vm_gateway.harness_wishlist = None;
            vm_gateway.flake_declarations = None;
            vm_gateway.worktree_openings = None;
            vm_gateway.landing_parks = None;
            vm_gateway.restart_parks = None;
            vm_gateway.gate_inspector = None;
            vm_gateway.remote_runs = None;
            if role != crate::coordinator_tools::QuarantineToolRole::Active {
                vm_gateway.question_tools = None;
            }
        }
        let vm_gateway = Arc::new(vm_gateway);
        let portal_gateway = Arc::clone(&vm_gateway);
        let vm_stop = Arc::clone(&stop);
        let vm_thread = match thread::Builder::new()
            .name(format!("mutator-vm-portal-{chat_id}"))
            .spawn(move || {
                vm_controller::serve_vm_portal(vm_listener, vm_credential, portal_gateway, vm_stop);
            }) {
            Ok(thread) => thread,
            Err(error) => {
                stop.raise();
                let _ = fs::remove_file(&socket_path);
                let _ = fs::remove_file(&diagnostic_socket_path);
                let _ = fs::remove_file(&soak_socket_path);
                let _ = fs::remove_file(&prepare_chat_socket_path);
                let _ = fs::remove_file(&picture_socket_path);
                let _ = fs::remove_file(&vm_socket_path);
                let _ = thread.join();
                let _ = diagnostic_thread.join();
                let _ = prepare_chat_thread.join();
                let _ = picture_thread.join();
                let _ = soak_thread.join();
                let _ = fs::remove_file(&access.client_path);
                let _ = fs::remove_file(&access.client_source);
                return Err(error).context("start private Mutator VM portal");
            }
        };
        Ok(Self {
            access,
            build_state,
            active_builds,
            stop,
            thread: Some(thread),
            unattended_gates,
            diagnostic_requests,
            diagnostic_thread: Some(diagnostic_thread),
            prepare_chat_requests,
            prepare_chat_thread: Some(prepare_chat_thread),
            picture_requests,
            picture_thread: Some(picture_thread),
            soak_controller,
            soak_thread: Some(soak_thread),
            vm_gateway,
            vm_thread: Some(vm_thread),
            workspace: shared_workspace,
            parked_turn_finishing,
        })
    }

    /// Hand the build loop the chat's workspace as it stands now: a
    /// workspace chat's, once it opened its worktree. An operation already
    /// running keeps the workspace it started with.
    pub fn replace_workspace(&self, workspace: &ChatWorkspace) {
        *self
            .workspace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = workspace.clone();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_portal_inboxes(
        &mut self,
    ) -> (
        seeddesk_wait::Sender<crate::PrepareChatPortalRequest>,
        seeddesk_wait::Sender<crate::DiagnosticPortalRequest>,
    ) {
        let (prepared, incoming) = seeddesk_wait::sync_channel(2).unwrap();
        self.prepare_chat_requests = incoming;
        let (diagnostic, incoming) = seeddesk_wait::sync_channel(2).unwrap();
        self.diagnostic_requests = incoming;
        (prepared, diagnostic)
    }

    pub fn vm_gateway(&self) -> &Arc<vm_controller::VmGateway> {
        &self.vm_gateway
    }

    pub fn access(&self) -> &BuildBrokerAccess {
        &self.access
    }

    pub fn build_state(&self) -> BrokerBuildState {
        self.build_state
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }

    /// Admits make check, make flake-gate, or a focused command without a client (refused while
    /// another gate runs); the broker owns the wait immediately. Other diagnostics need a client
    /// because they read client-staged revisions/repetitions or refs that may move.
    pub fn start_unattended(&self, requested: AuthenticatedBuildRequest) -> Result<String> {
        ensure!(
            matches!(
                requested.kind,
                BuildRequestKind::Acceptance
                    | BuildRequestKind::FlakeGate
                    | BuildRequestKind::FocusedCommand
                    | BuildRequestKind::PreviewBuild
            ) && !requested.profile
                && !requested.keep_going
                && requested.vm_case.is_none()
                && requested.vm_selection.is_none()
                && requested.focused_command.is_some()
                    == (requested.kind == BuildRequestKind::FocusedCommand),
            "only an authoritative gate, a Flake Gate, a focused command or a preview build can run without a client"
        );
        let (reply, answer) = mpsc::sync_channel(1);
        self.unattended_gates
            .try_send(UnattendedGateRequest { requested, reply })
            .map_err(|_| anyhow::anyhow!("The build broker is not taking a gate request now."))?;
        let deadline = UNATTENDED_GATE_ANSWER.deadline(Duration::from_secs(30));
        loop {
            match answer.recv_timeout(UNATTENDED_GATE_ANSWER.remaining(deadline)) {
                // The wait's own timeout only ends it early; the watchdog decides.
                Err(mpsc::RecvTimeoutError::Timeout)
                    if !UNATTENDED_GATE_ANSWER.expired(deadline) => {}
                Ok(answer) => return answer,
                Err(_) => bail!("The build broker did not answer the gate request."),
            }
        }
    }

    pub fn build_in_progress(&self) -> bool {
        self.active_builds.load(Ordering::Acquire) != 0 || self.soak_controller.in_progress()
    }

    /// Record whether an accepted park is waiting for its asking turn to end
    /// and be reaped. While active, the broker refuses client-initiated builds
    /// and the MCP gateway refuses tool calls for every provider.
    pub fn set_parked_turn_finishing(&self, active: bool) {
        if let Ok(mut state) = self.build_state.lock() {
            state.parked_turn_finishing = active;
            self.parked_turn_finishing.store(active, Ordering::Release);
        } else {
            self.parked_turn_finishing.store(active, Ordering::Release);
        }
    }

    /// Atomically checks that no brokered build or soak is running and arms parked-turn build
    /// refusal under build_state, preventing a client build from racing between admitting a park
    /// and answering the agent.
    pub fn begin_parked_turn_without_build(&self) -> bool {
        let Ok(mut state) = self.build_state.lock() else {
            return false;
        };
        if state.active.is_some()
            || self.active_builds.load(Ordering::Acquire) != 0
            || self.soak_controller.in_progress()
        {
            return false;
        }
        state.parked_turn_finishing = true;
        self.parked_turn_finishing.store(true, Ordering::Release);
        true
    }

    /// Snapshots the live attempt's elapsed time, bound preview, and turn gate cost under one lock
    /// so status never pairs mismatched attempts or pairs a running attempt with a count its own
    /// failure raised.
    pub fn active_gate(&self) -> Option<RunningGate> {
        let state = self.build_state.lock().ok()?;
        let active = state.active.as_ref()?;
        Some(RunningGate {
            flake_gate: active.flake_gate,
            attempt_id: active.attempt_id.clone(),
            elapsed: seeddesk_core::clock::behaviour_since(active.started_at),
            preview: active.preview.clone(),
            process_role: active.process_role.clone(),
            queued: active.queued,
            failures: state.failed_gates,
            diagnostic: active.diagnostic.clone(),
        })
    }

    /// The oldest authoritative-gate milestone the chat host has not yet
    /// committed to its transcript. It is cloned out of the lock because a
    /// transcript sync must never hold the build broker's activity mutex.
    pub fn next_gate_lifecycle_event(&self) -> Option<GateLifecycleEvent> {
        self.build_state
            .lock()
            .ok()?
            .gate_lifecycle
            .front()
            .cloned()
    }

    /// Retire exactly the milestone the chat host just recorded. A mismatch
    /// is a fault rather than permission to pop a newer event after a stale
    /// retry.
    pub fn retire_gate_lifecycle_event(&self, expected: &GateLifecycleEvent) -> Result<()> {
        let mut state = self
            .build_state
            .lock()
            .map_err(|_| anyhow::anyhow!("Mutator build activity lock was poisoned"))?;
        ensure!(
            state.gate_lifecycle.front() == Some(expected),
            "the authoritative gate lifecycle milestone changed before it was recorded"
        );
        state.gate_lifecycle.pop_front();
        Ok(())
    }

    /// Begin counting this chat's gate failures again, because the person has
    /// written to it and whatever the agent was struggling with before is no
    /// longer what they are waiting on.
    pub fn forget_gate_failures(&self) {
        if let Ok(mut state) = self.build_state.lock() {
            state.failed_gates = 0;
        }
    }

    pub fn request_readiness(&self) -> [std::os::fd::BorrowedFd<'_>; 3] {
        use std::os::fd::AsFd;
        [
            self.diagnostic_requests.as_fd(),
            self.prepare_chat_requests.as_fd(),
            self.picture_requests.as_fd(),
        ]
    }

    pub fn try_recv_diagnostic(
        &self,
    ) -> std::result::Result<DiagnosticPortalRequest, TryRecvError> {
        self.diagnostic_requests.try_recv()
    }

    pub fn try_recv_prepare_chat(
        &self,
    ) -> std::result::Result<PrepareChatPortalRequest, TryRecvError> {
        self.prepare_chat_requests.try_recv()
    }

    pub fn try_recv_picture(&self) -> std::result::Result<PicturePortalRequest, TryRecvError> {
        self.picture_requests.try_recv()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn recv_prepare_chat_within(
        &self,
        bound: &impl seeddesk_wait::Bound,
    ) -> std::result::Result<Option<PrepareChatPortalRequest>, mpsc::RecvError> {
        self.prepare_chat_requests
            .recv_within(bound)
            .expect("wait for a prepare-chat request")
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn recv_picture_within(
        &self,
        bound: &impl seeddesk_wait::Bound,
    ) -> std::result::Result<Option<PicturePortalRequest>, mpsc::RecvError> {
        self.picture_requests
            .recv_within(bound)
            .expect("wait for a picture request")
    }
}

impl Drop for ChatBuildBroker {
    fn drop(&mut self) {
        self.stop.raise();
        // Unlink first so no new client can enter while an in-flight build is
        // being terminated. The open listener remains valid until its thread
        // observes the stop flag.
        let _ = fs::remove_file(&self.access.socket_path);
        let _ = fs::remove_file(&self.access.diagnostic_socket_path);
        let _ = fs::remove_file(&self.access.soak_socket_path);
        let _ = fs::remove_file(&self.access.prepare_chat_socket_path);
        let _ = fs::remove_file(&self.access.picture_socket_path);
        let _ = fs::remove_file(&self.access.vm_socket_path);
        self.soak_controller.shutdown();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.diagnostic_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.prepare_chat_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.picture_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.soak_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.vm_thread.take() {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.access.client_path);
        let _ = fs::remove_file(&self.access.client_source);
    }
}

/// Pins the running executable's inode process-wide so it survives binary replacement/unlinking;
/// Bubblewrap sees only these read-only descriptors, and each bind mount independently retains the
/// inode.
pub fn pinned_client_descriptors() -> Result<[std::os::fd::RawFd; 2]> {
    use std::os::fd::AsRawFd;
    static IMAGE: std::sync::OnceLock<(File, File)> = std::sync::OnceLock::new();
    if IMAGE.get().is_none() {
        let file = File::open("/proc/self/exe").context("pin the running Mutator client image")?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.mode() & 0o111 != 0,
            "the running Mutator client image must be executable"
        );
        // Bubblewrap consumes each --ro-bind-fd source, so each destination
        // needs its own descriptor. Both pin the same executable inode.
        let second = file.try_clone()?;
        let _ = IMAGE.set((file, second));
    }
    let (first, second) = IMAGE.get().expect("the running image was pinned");
    Ok([first.as_raw_fd(), second.as_raw_fd()])
}

#[cfg(any(test, feature = "test-support"))]
pub fn pinned_client_image() -> Result<std::path::PathBuf> {
    // descriptor-path: in-process a test reads the metadata of this process's
    // own pinned image
    Ok(std::path::PathBuf::from(format!(
        "/proc/self/fd/{}",
        pinned_client_descriptors()?[0]
    )))
}

pub fn prepare_private_broker_path(path: &Path, socket: bool) -> Result<()> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    let expected_type = if socket {
        metadata.file_type().is_socket()
    } else {
        metadata.file_type().is_file()
    };
    if !expected_type || metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "refusing to replace unexpected private Mutator broker path {}",
            path.display()
        );
    }
    fs::remove_file(path).with_context(|| {
        format!(
            "remove stale private Mutator broker path {}",
            path.display()
        )
    })
}

pub struct UnattendedGateRequest {
    requested: AuthenticatedBuildRequest,
    reply: mpsc::SyncSender<Result<String>>,
}

/// The chat host asks for one unattended gate at a time and waits for the
/// answer, so a second request only ever stands while the first is answered.
const MAX_PENDING_UNATTENDED_GATES: usize = 2;

/// The build loop answers an unattended gate request within one poll of its
/// listener; the chat host's tick waits for that answer.
const UNATTENDED_GATE_ANSWER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.unattended_gate_answer");

/// Starts an unattended gate with a socket pair drained by a sink thread because a gate aborts if
/// its client disconnects before jobs start; gate output is still preserved in the retained log.
fn begin_unattended_gate(
    requested: AuthenticatedBuildRequest,
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    active_builds: &Arc<AtomicUsize>,
    stop: &Arc<seeddesk_wait::Flag>,
) -> Result<(String, seeddesk_wait::Thread<()>)> {
    let (gate_end, mut client_end) =
        UnixStream::pair().context("open the unattended gate's output")?;
    // Reads until every copy of the gate's end is gone: the gate ends its
    // connection when it finishes, and every earlier return drops it.
    let drain = thread::Builder::new()
        .name("mutator-gate-unattended-output".to_owned())
        .spawn(move || {
            let _ = io::copy(&mut client_end, &mut io::sink());
        })
        .context("start reading the unattended gate's output")?;
    let begun_ns = crate::gate::timing::monotonic_ns();
    let active_build = match ActiveBrokerBuild::begin(build_state, active_builds) {
        Ok(active_build) => active_build,
        Err(error) => {
            drop(gate_end);
            let _ = drain.join();
            return Err(error);
        }
    };
    active_build.timing.admit(begun_ns, begun_ns);
    active_build.detached.store(true, Ordering::Release);
    let attempt_id = active_build.attempt_id.clone();
    let execution = execution.clone();
    let state = Arc::clone(build_state);
    let worker_stop = Arc::clone(stop);
    let worker = seeddesk_wait::spawn(
        thread::Builder::new().name("mutator-gate-worker".to_owned()),
        move || {
            if let Err(error) = run_authenticated_build(
                gate_end,
                &execution,
                &state,
                &worker_stop,
                &active_build,
                requested,
            ) {
                let _ = diagnostic_line(format!(
                    "Mutator chat {} unattended gate failed: {error:#}\n",
                    execution.chat_id
                ));
            }
            let _ = drain.join();
        },
    )
    .context("start the unattended gate's worker")?;
    Ok((attempt_id, worker))
}

const NO_GATES_REFUSAL: &str = "This chat's coordinator chose No gates for it, so it runs neither `make check` nor `make flake-gate`: the coordinator gates the combined work. Commit, then report the commit with `report_to_coordinator`. Diagnostics such as `make focused`, `make job` and `make test-vm` still run.";

/// Refuses acceptance and Flake Gate when a coordinator set No gates (until person takeover;
/// diagnostics still run). An unreadable record refuses nothing because gating grants no offer on
/// its own.
fn refused_by_coordinator(
    execution: &BuildBrokerExecution,
    requested: &AuthenticatedBuildRequest,
) -> Option<&'static str> {
    if !matches!(
        requested.kind,
        BuildRequestKind::Acceptance | BuildRequestKind::FlakeGate
    ) {
        return None;
    }
    let store = execution.process_store.as_ref()?;
    let identity = execution.workspace().identity;
    let child = store.read_child_setting(&identity).ok().flatten()?;
    child.refuses_gates().then_some(NO_GATES_REFUSAL)
}

fn refused_for_quarantine(
    execution: &BuildBrokerExecution,
    _requested: &AuthenticatedBuildRequest,
) -> Option<&'static str> {
    let workspace = execution.workspace();
    let store = execution
        .process_store
        .clone()
        .map_or_else(|| ChatStore::open(&workspace.canonical_root), Ok);
    let Ok(store) = store else {
        return Some(
            "This chat's quarantine record cannot be read, so Mutator refused this action to fail closed.",
        );
    };
    crate::coordination::quarantine_refusal(&store, &workspace.identity)
}

pub fn build_broker_loop(
    listener: UnixListener,
    unattended_gates: seeddesk_wait::Receiver<UnattendedGateRequest>,
    execution: BuildBrokerExecution,
    credential: String,
    build_state: Arc<Mutex<BrokerBuildState>>,
    active_builds: Arc<AtomicUsize>,
    stop: Arc<seeddesk_wait::Flag>,
) {
    // Ending this loop ends the listener itself, so it refuses at once even
    // while a child another thread is forking still holds a copy of it.
    let listener = seeddesk_core::socket_end::EndOnDrop::new(listener);
    let mut worker: Option<seeddesk_wait::Thread<()>> = None;
    let offer_answers = Arc::new(AtomicUsize::new(0));
    let scheduler_answers = Arc::new(AtomicUsize::new(0));
    while !stop.is_raised() {
        if worker
            .as_ref()
            .is_some_and(seeddesk_wait::Thread::is_finished)
        {
            let _ = worker.take().expect("finished worker").join();
        }
        while let Ok(request) = unattended_gates.try_recv() {
            if worker.is_some() && active_builds.load(Ordering::Acquire) == 0 {
                let _ = worker.take().expect("retired worker").join();
            }
            let answer = if worker.is_some() {
                Err(anyhow::anyhow!("A gate is already running for this chat."))
            } else if let Some(refusal) = refused_for_quarantine(&execution, &request.requested)
                .or_else(|| refused_by_coordinator(&execution, &request.requested))
            {
                Err(anyhow::anyhow!(refusal))
            } else {
                begin_unattended_gate(
                    request.requested,
                    &execution,
                    &build_state,
                    &active_builds,
                    &stop,
                )
                .map(|(attempt_id, started)| {
                    worker = Some(started);
                    attempt_id
                })
            };
            let _ = request.reply.try_send(answer);
        }
        match listener.accept() {
            Ok((mut stream, _address)) => {
                let admitted_ns = crate::gate::timing::monotonic_ns();
                let requested = match authenticate_build_connection(&mut stream, &credential) {
                    Ok(BrokerRequest::Build(requested)) => requested,
                    // A question rather than a build: answered beside
                    // whatever gate runs, and never refused because one does.
                    Ok(BrokerRequest::Offer(format)) => {
                        answer_offer(stream, &execution, &build_state, &offer_answers, format);
                        continue;
                    }
                    Ok(BrokerRequest::Scheduler(query)) => {
                        answer_scheduler_query(stream, &execution, &scheduler_answers, query);
                        continue;
                    }
                    Err(error) => {
                        let _ =
                            diagnostic_line(format!("Mutator build request refused: {error:#}\n"));
                        seeddesk_core::socket_end::end_socket(&stream);
                        continue;
                    }
                };
                let authenticated_ns = crate::gate::timing::monotonic_ns();
                if worker
                    .as_ref()
                    .is_some_and(seeddesk_wait::Thread::is_finished)
                    || (worker.is_some() && active_builds.load(Ordering::Acquire) == 0)
                {
                    let _ = worker.take().expect("retired worker").join();
                }
                if build_state
                    .lock()
                    .is_ok_and(|state| state.parked_turn_finishing)
                {
                    let _ = send_build_broker_error(
                        &mut stream,
                        crate::host::runtime::parked_turn::PARKED_TURN_BUILD_REFUSAL,
                    );
                    continue;
                }
                if worker.is_some() {
                    let active_attempt = build_state
                        .lock()
                        .ok()
                        .and_then(|state| state.active.as_ref().map(|a| a.attempt_id.clone()));
                    let refusal = match active_attempt {
                        Some(attempt_id) => format!(
                            "A gate is already running for this chat (attempt {attempt_id}). Use inspect_gate to examine it (with park: true to wait for it), or cancel_gate to cancel that exact attempt before starting another build."
                        ),
                        None => "A gate is already running for this chat. Use inspect_gate to examine it (with park: true to wait for it), or cancel_gate to cancel that exact attempt before starting another build.".to_owned(),
                    };
                    let _ = send_build_broker_error(&mut stream, &refusal);
                    continue;
                }
                if let Some(refusal) = refused_for_quarantine(&execution, &requested)
                    .or_else(|| refused_by_coordinator(&execution, &requested))
                {
                    let _ = send_build_broker_error(&mut stream, refusal);
                    continue;
                }
                let active_build =
                    match ActiveBrokerBuild::begin_client(&build_state, &active_builds) {
                        Ok(active) => active,
                        Err(error) => {
                            let _ = send_build_broker_error(
                                &mut stream,
                                &format!("Could not start this gate: {error:#}"),
                            );
                            continue;
                        }
                    };
                active_build.timing.admit(admitted_ns, authenticated_ns);
                let worker_stream = match stream.try_clone() {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = send_build_broker_error(
                            &mut stream,
                            &format!("Could not open the gate output: {error}"),
                        );
                        continue;
                    }
                };
                let execution = execution.clone();
                let state = Arc::clone(&build_state);
                let worker_stop = Arc::clone(&stop);
                match seeddesk_wait::spawn(
                    thread::Builder::new().name("mutator-gate-worker".to_owned()),
                    move || {
                        if let Err(error) = run_authenticated_build(
                            worker_stream,
                            &execution,
                            &state,
                            &worker_stop,
                            &active_build,
                            requested,
                        ) {
                            let _ = diagnostic_line(format!(
                                "Mutator chat {} build broker failed: {error:#}\n",
                                execution.chat_id
                            ));
                        }
                    },
                ) {
                    Ok(thread) => worker = Some(thread),
                    Err(error) => {
                        let _ = send_build_broker_error(
                            &mut stream,
                            &format!("Could not start the gate worker: {error}"),
                        );
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut watched = vec![
                    (listener.as_fd(), seeddesk_wait::Interest::Readable),
                    (unattended_gates.as_fd(), seeddesk_wait::Interest::Readable),
                    (stop.as_fd(), seeddesk_wait::Interest::Readable),
                ];
                if let Some(worker) = worker.as_ref() {
                    watched.push((worker.as_fd(), seeddesk_wait::Interest::Readable));
                }
                if let Err(error) = seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever) {
                    let _ = diagnostic_line(format!(
                        "Mutator build broker could not wait for its clients: {error}\n"
                    ));
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                let _ = diagnostic_line(format!("Mutator build broker accept failed: {error}\n"));
                break;
            }
        }
    }
    if let Some(worker) = worker {
        let _ = worker.join();
    }
}

enum BrokerRequest {
    Build(AuthenticatedBuildRequest),
    Offer(OfferFormat),
    /// One read-only `SDScheduler` command about the chat's own checkouts,
    /// which its sandbox cannot ask the service itself.
    Scheduler(serde_json::Value),
}

/// How many scheduler questions the broker answers at once. A gate's
/// planning asks a few in turn; more than this at once is a client asking in
/// a loop, which is told to ask again.
const MAX_SCHEDULER_ANSWERS: usize = 4;

/// How long the service may take over one scheduler question: a plan of the
/// whole tree with its environment probe takes seconds, a cold one longer.
const SCHEDULER_ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

/// Security boundary: SDScheduler reads whatever path it is pointed at, so queries are refused
/// unless worktree and asset checkouts lie in this chat's directory or the shared Asset
/// Repositories store.
fn scheduler_query_refusal(query: &serde_json::Value, workspace: &ChatWorkspace) -> Option<String> {
    let own = std::fs::canonicalize(&workspace.directory).ok();
    let store = std::env::var_os("HOME").map(|home| {
        Path::new(&home).join(seeddesk_asset_repositories::locations::STORE_UNDER_HOME)
    });
    let store = store.and_then(|store| std::fs::canonicalize(store).ok());
    let allowed = |named: &str, clone_allowed: bool| {
        let Ok(path) = std::fs::canonicalize(named) else {
            return false;
        };
        own.as_ref().is_some_and(|own| path.starts_with(own))
            || (clone_allowed && store.as_ref().is_some_and(|store| path.starts_with(store)))
    };
    if let Some(worktree) = query.get("worktree") {
        match worktree.as_str() {
            Some(named) if allowed(named, false) => {}
            _ => return Some(format!("{worktree} is no checkout of this chat's")),
        }
    }
    for asset in query
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        match asset.get("checkout").and_then(serde_json::Value::as_str) {
            Some(named) if allowed(named, true) => {}
            _ => return Some(format!("{asset} names no checkout this chat reads")),
        }
    }
    None
}

/// Answer one read-only `SDScheduler` command on a thread of its own, so the
/// broker goes on accepting gates and their cancellations meanwhile: the
/// service's own one-line JSON reply, or one naming why it was not asked.
fn answer_scheduler_query(
    mut stream: UnixStream,
    execution: &BuildBrokerExecution,
    answering: &Arc<AtomicUsize>,
    query: serde_json::Value,
) {
    if answering.fetch_add(1, Ordering::AcqRel) >= MAX_SCHEDULER_ANSWERS {
        answering.fetch_sub(1, Ordering::AcqRel);
        let _ = send_build_broker_error(
            &mut stream,
            "This chat's broker is already forwarding several SDScheduler questions. Ask again once they are answered.",
        );
        return;
    }
    let workspace = execution.workspace();
    let finished = Arc::clone(answering);
    let spawned = thread::Builder::new()
        .name("mutator-scheduler-answer".to_owned())
        .spawn(move || {
            let reply = match scheduler_query_refusal(&query, &workspace) {
                Some(refusal) => serde_json::json!({"done": true, "error": refusal}),
                None => {
                    let shared = workspace.common_git_directory.join("seeddesk");
                    let socket = seeddesk_workflow::sdscheduler_ipc::socket_path(&shared);
                    match seeddesk_workflow::sdscheduler_ipc::ask(
                        &socket,
                        &query,
                        SCHEDULER_ANSWER_TIMEOUT,
                    ) {
                        Ok(reply) => reply,
                        Err(error) => {
                            serde_json::json!({"done": true, "error": format!("{error:#}")})
                        }
                    }
                }
            };
            let mut line = reply.to_string();
            line.push('\n');
            if let Err(error) = write_offer_answer(&mut stream, line.as_bytes()) {
                let _ = diagnostic_line(format!(
                    "mutator_scheduler_answer_unsent chat={} reason={}\n",
                    workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
            finished.fetch_sub(1, Ordering::AcqRel);
        });
    if let Err(error) = spawned {
        answering.fetch_sub(1, Ordering::AcqRel);
        let _ = diagnostic_line(format!(
            "mutator_scheduler_answer_unstarted reason={}\n",
            serde_json::to_string(&error.to_string()).unwrap_or_default()
        ));
    }
}

/// How many offer questions the broker answers at once. Each is one
/// workspace inspection of a few seconds at most, so more than this is a
/// client asking in a loop, which is told to ask again.
const MAX_OFFER_ANSWERS: usize = 2;

/// Answers on its own thread so gate acceptance and cancellation never block. Computes the host's
/// exact offer from workspace inspection, preview path rule, and durable proof without building or
/// mutating state.
fn answer_offer(
    mut stream: UnixStream,
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    answering: &Arc<AtomicUsize>,
    format: OfferFormat,
) {
    if answering.fetch_add(1, Ordering::AcqRel) >= MAX_OFFER_ANSWERS {
        answering.fetch_sub(1, Ordering::AcqRel);
        let _ = send_build_broker_error(
            &mut stream,
            "This chat's broker is already answering what its range is offered. Ask again once that answer arrives.",
        );
        return;
    }
    let workspace = execution.workspace();
    let attestation = build_state
        .lock()
        .ok()
        .and_then(|state| state.attestation.clone());
    let finished = Arc::clone(answering);
    let spawned = thread::Builder::new()
        .name("mutator-offer-answer".to_owned())
        .spawn(move || {
            let report = crate::gate::OfferReport::inspect(&workspace, attestation.as_ref());
            let answer = match format {
                OfferFormat::Human => report.human(),
                OfferFormat::Json => format!("{}\n", report.json()),
            };
            if let Err(error) = write_offer_answer(&mut stream, answer.as_bytes()) {
                let _ = diagnostic_line(format!(
                    "mutator_offer_answer_unsent chat={} reason={}\n",
                    workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
            seeddesk_core::socket_end::end_socket(&stream);
            finished.fetch_sub(1, Ordering::AcqRel);
        });
    if let Err(error) = spawned {
        answering.fetch_sub(1, Ordering::AcqRel);
        let _ = diagnostic_line(format!(
            "mutator_offer_answer_unstarted reason={}\n",
            serde_json::to_string(&error.to_string()).unwrap_or_default()
        ));
    }
}

fn write_offer_answer(stream: &mut UnixStream, answer: &[u8]) -> Result<()> {
    stream
        .set_write_timeout(Some(BUILD_BROKER_STREAM_TIMEOUT))
        .context("bound the offer answer's writes")?;
    for chunk in answer.chunks(BUILD_BROKER_IO_CHUNK_BYTES) {
        write_build_frame(&mut *stream, BUILD_FRAME_STDOUT, chunk)?;
    }
    write_build_frame(&mut *stream, BUILD_FRAME_STATUS, &0_i32.to_be_bytes())
}

fn authenticate_build_connection(
    stream: &mut UnixStream,
    credential: &str,
) -> Result<BrokerRequest> {
    if unix_peer_uid(stream).context("read Mutator build client credentials")?
        != unsafe { libc::geteuid() }
    {
        let _ = send_build_broker_error(stream, "request rejected");
        bail!("Mutator build client has the wrong Unix user identity");
    }
    stream
        .set_read_timeout(Some(BUILD_BROKER_REQUEST_TIMEOUT))
        .context("bound Mutator build broker request read")?;
    stream
        .set_write_timeout(Some(BUILD_BROKER_REQUEST_TIMEOUT))
        .context("bound Mutator build broker refusal write")?;
    let mut request = Vec::new();
    (&mut *stream)
        .take((BUILD_BROKER_REQUEST_MAX_BYTES + 1) as u64)
        .read_to_end(&mut request)
        .context("read Mutator build broker request")?;
    stream
        .set_read_timeout(None)
        .context("clear Mutator build broker request timeout")?;
    let requested = (request.len() <= BUILD_BROKER_REQUEST_MAX_BYTES)
        .then(|| {
            authenticate_build_broker_request(&request, credential)
                .map(BrokerRequest::Build)
                .or_else(|| {
                    authenticate_offer_request(&request, credential).map(BrokerRequest::Offer)
                })
                .or_else(|| {
                    authenticate_scheduler_query(&request, credential).map(BrokerRequest::Scheduler)
                })
        })
        .flatten();
    let Some(requested) = requested else {
        let _ = send_build_broker_error(stream, "request rejected");
        bail!("Mutator build client authentication failed");
    };
    Ok(requested)
}

fn run_authenticated_build(
    mut stream: UnixStream,
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    stop: &Arc<seeddesk_wait::Flag>,
    active_build: &ActiveBrokerBuild,
    requested: AuthenticatedBuildRequest,
) -> Result<()> {
    if stop.is_raised() {
        let _ = send_build_broker_error(&mut stream, "build broker is stopping");
        return Ok(());
    }
    // Gates require an opened worktree for workspace chats, whereas their diagnostics and all
    // operations of asset-repo-only chats run in super::operation::gated_workspace.
    if !super::operation::has_gated_checkout(&execution.workspace(), requested.kind) {
        let _ = send_build_broker_error(&mut stream, crate::NO_WORKTREE_SENTENCE);
        return Ok(());
    }
    if requested.fresh {
        super::operation::write_preparation_frame(
            active_build,
            &mut stream,
            crate::gate::protocol::BUILD_FRAME_STDOUT,
            b"GATE_FRESH changes nothing: a job that passed for these inputs never runs again.\n",
        )?;
    }
    if (requested.profile && requested.kind != BuildRequestKind::Acceptance)
        || (requested.keep_going
            && !matches!(
                requested.kind,
                BuildRequestKind::Acceptance | BuildRequestKind::FlakeGate
            ))
    {
        let _ = send_build_broker_error(
            &mut stream,
            "only an acceptance gate takes the profile option, and only it or a Flake Gate keep-going; make test-all-profile is its own operation",
        );
        bail!("an acceptance option arrived on a build request that takes none");
    }
    let run = match requested.kind {
        BuildRequestKind::Acceptance => run_brokered_build(
            stream.try_clone()?,
            execution,
            build_state,
            stop,
            active_build,
            requested.profile,
            requested.keep_going,
        ),
        BuildRequestKind::FlakeGate => super::operation::run_brokered_operation(
            stream.try_clone()?,
            execution,
            build_state,
            stop,
            active_build,
            super::operation::BrokeredOperation {
                keep_going: requested.keep_going,
                ..super::operation::BrokeredOperation::plain(BuildRequestKind::FlakeGate)
            },
        ),
        BuildRequestKind::VmLab { fault_twins } => run_brokered_vm_lab_build(
            stream.try_clone()?,
            execution,
            build_state,
            stop,
            active_build,
            fault_twins,
        ),
        BuildRequestKind::TestAllProfile(mode) => run_brokered_test_all_profile(
            stream.try_clone()?,
            execution,
            build_state,
            stop,
            active_build,
            mode,
        ),
        BuildRequestKind::FocusedVm(_)
        | BuildRequestKind::FocusedCommand
        | BuildRequestKind::FreshInstall
        | BuildRequestKind::PreviewBuild => super::operation::run_brokered_operation(
            stream.try_clone()?,
            execution,
            build_state,
            stop,
            active_build,
            super::operation::BrokeredOperation::of(&requested),
        ),
    };
    if run
        .as_ref()
        .is_err_and(seeddesk_workflow::gate_checkpoint::is_storage_error)
    {
        active_build.host_unusable.store(true, Ordering::Release);
    }
    let host_unusable = active_build.host_unusable.load(Ordering::Acquire);
    if let Err(error) = &run {
        let detail = format!("could not execute the isolated build: {error:#}");
        active_build.retain_broker_detail(&detail);
        if !answer_failed_attempt(&mut stream, active_build, &detail) {
            active_build.timing.cancel();
        }
    }
    let ending = if active_build.completed_successfully() {
        GateLogResult::Passed
    } else if host_unusable {
        GateLogResult::HostUnusable
    } else if active_build.cancelled() {
        GateLogResult::Cancelled
    } else if run.is_err() {
        GateLogResult::Error
    } else if active_build
        .output_log()
        .is_some_and(|log| log.was_terminated())
    {
        GateLogResult::Interrupted
    } else {
        GateLogResult::Failed
    };
    if let Some(log) = active_build.output_log() {
        log.finish(
            ending,
            seeddesk_core::clock::behaviour_since(active_build.started_at),
        );
    }
    if matches!(
        requested.kind,
        BuildRequestKind::Acceptance | BuildRequestKind::TestAllProfile(_)
    ) && !host_unusable
    {
        record_check_history(execution, build_state, active_build, ending, requested.kind);
    }
    active_build.timing.cancel_if_cut_short(
        run.is_ok(),
        stop.is_raised(),
        active_build.cancelled(),
    );
    active_build.timing.finish(
        &gated_checkout_of(execution),
        active_build.completed_successfully(),
    );
    // Nothing more is written to this client. End the connection itself so it
    // reads its end now, not once every child forked meanwhile has exec'd.
    seeddesk_core::socket_end::end_socket(&stream);
    run
}

/// Fences active_build before telling the waiting client it failed (unless already parked),
/// preventing a race where the agent ends its turn on the error while recording is still in flight
/// and gets re-parked and woken twice.
pub(in crate::gate) fn answer_failed_attempt(
    stream: &mut UnixStream,
    active_build: &ActiveBrokerBuild,
    detail: &str,
) -> bool {
    let _ = active_build.begin_finalization();
    if active_build.client_cancellation_answered() || active_build.broker_owns_wait() {
        return true;
    }
    if send_build_broker_error(stream, detail).is_ok() {
        return true;
    }
    // The client disappeared before reading this failure: mark the attempt
    // disconnected so the chat host still delivers the failure to the agent.
    active_build.note_client_disconnected();
    true
}

/// Returns the checkout where this chat's gates run and store records (SeedDesk worktree or
/// gated_workspace), falling back to its own workspace (which holds no gate records) when neither
/// exists.
fn gated_checkout_of(execution: &BuildBrokerExecution) -> crate::ChatWorkspace {
    let workspace = execution.workspace();
    match workspace.gated_checkout() {
        Ok(Some(gated)) => gated,
        _ => workspace,
    }
}

/// Carries the gate's summary to check history once the sandbox exits, adding broker context (skips
/// attempts that never launched a gate; includes exact-snapshot Full Repository runs as
/// references). Observation only: errors log a diagnostic line without failing the attempt.
fn record_check_history(
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    active_build: &ActiveBrokerBuild,
    ending: GateLogResult,
    kind: BuildRequestKind,
) {
    let Some(commit) = build_state.lock().ok().and_then(|state| {
        let active = state
            .active
            .as_ref()
            .filter(|active| active.attempt_id == active_build.attempt_id)?;
        if kind == BuildRequestKind::Acceptance {
            active.preview.as_ref()?;
        }
        active.head_oid.clone()
    }) else {
        return;
    };
    let workspace = &gated_checkout_of(execution);
    if matches!(kind, BuildRequestKind::TestAllProfile(_))
        && !(active_build.ran_committed_snapshot()
            && workspace
                .inspect()
                .is_ok_and(|assessment| !assessment.dirty && assessment.head_oid == commit))
    {
        return;
    }
    let recorded = crate::shared_seeddesk_state_directory(&workspace.common_git_directory)
        .and_then(|shared| {
            seeddesk_workflow::check_history::record(
                &workspace.path,
                &shared,
                &seeddesk_workflow::check_history::Run {
                    source: seeddesk_workflow::check_history::Source::Chat {
                        chat: &workspace.identity,
                    },
                    attempt: &active_build.attempt_id,
                    commit: &commit,
                    base: Some(&workspace.base_oid),
                    started_unix_ms: active_build.started_unix_ms,
                    ended_unix_ms: crate::now_unix_ms(),
                    verdict: match ending {
                        GateLogResult::Passed => seeddesk_workflow::check_history::Verdict::Passed,
                        GateLogResult::Failed => seeddesk_workflow::check_history::Verdict::Failed,
                        GateLogResult::Cancelled => {
                            seeddesk_workflow::check_history::Verdict::Cancelled
                        }
                        GateLogResult::Interrupted => {
                            seeddesk_workflow::check_history::Verdict::Interrupted
                        }
                        GateLogResult::Error | GateLogResult::HostUnusable => {
                            seeddesk_workflow::check_history::Verdict::Error
                        }
                    },
                },
            )
        });
    if let Err(error) = recorded {
        let _ = diagnostic_line(format!("check_history_unrecorded error={error:#}\n"));
    }
}

pub fn send_build_broker_error(stream: &mut UnixStream, detail: &str) -> Result<()> {
    let bytes = detail.as_bytes();
    let bounded = &bytes[..bytes.len().min(BUILD_BROKER_FRAME_MAX_BYTES)];
    write_build_frame(stream, BUILD_FRAME_ERROR, bounded)
}

#[cfg(test)]
mod failed_attempt_tests {
    use super::*;
    use crate::gate::broker::inspection::GateInspector;
    use std::sync::{atomic::AtomicUsize, Arc, Mutex};

    /// Recording must fence before answering the client so a turn ending while recording is in
    /// flight cannot see the failed attempt as parkable and wake the agent a second time with the
    /// same result.
    #[test]
    fn a_failed_attempt_answered_to_its_client_can_no_longer_be_parked() {
        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let active = ActiveBrokerBuild::begin(&state, &Arc::new(AtomicUsize::new(0))).unwrap();
        active.note_phase("running", Some(&"b".repeat(40)));
        let inspector = GateInspector::new(Arc::clone(&state), None);
        assert!(inspector.parkable_attempt().is_some());

        let (mut broker_end, mut client_end) = UnixStream::pair().unwrap();
        assert!(answer_failed_attempt(
            &mut broker_end,
            &active,
            "the snapshot is not clean"
        ));
        drop(broker_end);
        let mut said = Vec::new();
        client_end.read_to_end(&mut said).unwrap();
        assert_eq!(said[0], BUILD_FRAME_ERROR);
        assert!(String::from_utf8_lossy(&said).contains("the snapshot is not clean"));

        assert!(inspector.parkable_attempt().is_none());
        assert!(inspector
            .adopt_exact(&active.attempt_id, &"b".repeat(40))
            .is_err());
        assert!(!active.broker_owns_wait());
    }

    #[test]
    fn a_failed_attempt_a_park_took_over_says_nothing_to_its_old_client() {
        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let active = ActiveBrokerBuild::begin(&state, &Arc::new(AtomicUsize::new(0))).unwrap();
        active.note_phase("running", Some(&"b".repeat(40)));
        let inspector = GateInspector::new(Arc::clone(&state), None);
        inspector
            .adopt_exact(&active.attempt_id, &"b".repeat(40))
            .unwrap();

        let (mut broker_end, mut client_end) = UnixStream::pair().unwrap();
        assert!(answer_failed_attempt(
            &mut broker_end,
            &active,
            "the snapshot is not clean"
        ));
        drop(broker_end);
        let mut said = Vec::new();
        client_end.read_to_end(&mut said).unwrap();
        assert!(said.is_empty());
    }

    #[test]
    fn a_queued_cancellation_answer_is_not_replaced_by_a_final_failure_answer() {
        use crate::gate::protocol::BUILD_FRAME_HEARTBEAT;
        let state = Arc::new(Mutex::new(BrokerBuildState::default()));
        let count = Arc::new(AtomicUsize::new(0));
        let active = ActiveBrokerBuild::begin(&state, &count).unwrap();
        active.note_phase("preparing sandbox", Some(&"d".repeat(40)));
        active.note_retained_admission();
        let inspector = GateInspector::new(Arc::clone(&state), None);
        assert_eq!(
            inspector.cancel(&active.attempt_id).outcome,
            crate::vm_bridge::VmPortalOutcome::Ok
        );
        let (mut broker, mut client) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        super::super::operation::write_preparation_frame(
            &active,
            &mut broker,
            BUILD_FRAME_HEARTBEAT,
            &[],
        )
        .unwrap();
        assert!(answer_failed_attempt(
            &mut broker,
            &active,
            "later ordinary reconciliation ended"
        ));
        let mut said = Vec::new();
        client.read_to_end(&mut said).unwrap();
        let mut frames = Vec::new();
        let mut at = 0;
        while at < said.len() {
            assert!(at + 5 <= said.len());
            let size = u32::from_be_bytes(said[at + 1..at + 5].try_into().unwrap()) as usize;
            assert!(at + 5 + size <= said.len());
            frames.push((said[at], said[at + 5..at + 5 + size].to_vec()));
            at += 5 + size;
        }
        assert_eq!(
            frames.iter().map(|frame| frame.0).collect::<Vec<_>>(),
            vec![crate::gate::protocol::BUILD_FRAME_TIMING, BUILD_FRAME_ERROR]
        );
        let cancellation: crate::gate::timing::TimingCancellation =
            serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(cancellation.cancelled_attempt, active.attempt_id);
        assert!(String::from_utf8_lossy(&frames[1].1).contains("Inspect it until cleanup finishes"));
        assert_eq!(count.load(std::sync::atomic::Ordering::Acquire), 1);
    }
}

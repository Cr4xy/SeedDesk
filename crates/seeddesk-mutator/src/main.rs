use std::{io, thread};

use anyhow::{ensure, Context, Result};
#[cfg(test)]
use smithay_client_toolkit::data_device_manager::ReadPipe;

use seeddesk_core::{
    application_crash::MUTATOR_APPLICATION_CRASH_ARGUMENT_PREFIX, build_identity::build_id,
};

macro_rules! widget_source {
    ($purpose:ident) => {
        WidgetSource::at(
            build_id(),
            file!(),
            line!(),
            column!(),
            WidgetSourcePurpose::$purpose,
        )
    };
}

// The release build refuses a production executable carrying this marker
// (`seeddesk_core::test_only_features`).
#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-mutator/fault-injection");

mod chat;
mod frontend;
mod gate_runners;
mod gpu;
mod localization;
mod manager;
/// Message markdown stays private to this crate rather than the shared crate because neither the
/// broker nor anything else in the repo reads or draws it.
mod markdown;
use seeddesk_stall_client as stall_client;
mod stalls;
mod test_jobs;
mod ui;
#[cfg(test)]
mod vm_chat_seed;

pub(crate) use chat::*;
pub(crate) use frontend::wayland::*;
pub(crate) use frontend::*;
pub(crate) use seeddesk_mutator_backend::*;
pub(crate) use seeddesk_mutator_backend::{quarantine, questions};
pub(crate) use stall_client::FrameSite;
pub(crate) use stalls::FrameMonitor;
pub(crate) use ui::paint::*;
pub(crate) use ui::review::*;
pub(crate) use ui::theme::*;
pub(crate) use ui::transcript::*;
pub(crate) use ui::view::*;

const MUTATOR_FRONTEND_COMM: &[u8] = b"mutator-ui";

fn set_mutator_frontend_comm() -> Result<()> {
    ensure!(
        !MUTATOR_FRONTEND_COMM.is_empty() && MUTATOR_FRONTEND_COMM.len() < 16,
        "Mutator frontend comm must contain 1..=15 bytes"
    );
    let mut requested = [0_u8; 16];
    requested[..MUTATOR_FRONTEND_COMM.len()].copy_from_slice(MUTATOR_FRONTEND_COMM);
    if unsafe { libc::prctl(libc::PR_SET_NAME, requested.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("set Mutator frontend process comm");
    }
    let mut actual = [0_u8; 16];
    if unsafe { libc::prctl(libc::PR_GET_NAME, actual.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("verify Mutator frontend process comm");
    }
    ensure!(
        actual == requested,
        "kernel recorded an unexpected Mutator frontend process comm"
    );
    Ok(())
}

/// Capture and clear activation env vars before spawning long-lived children so child roles see
/// them absent and receive per-window/per-press tokens explicitly.
fn take_activation_environment() -> Option<String> {
    let token = std::env::var(XDG_ACTIVATION_TOKEN_ENVIRONMENT).ok();
    std::env::remove_var(XDG_ACTIVATION_TOKEN_ENVIRONMENT);
    std::env::remove_var(DESKTOP_STARTUP_ID_ENVIRONMENT);
    token.filter(|token| valid_activation_token(token))
}

fn main() {
    // Must run first using raw `args_os` before UTF-8 arg parsing or Mutator init: invoked in a
    // short Bubblewrap sandbox by `seeddesk_core::read_only_view::make` with an fd and sandbox
    // paths.
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(
            seeddesk_core::read_only_view::READ_ONLY_VIEW_ARGUMENT,
        ))
    {
        let arguments = std::env::args().skip(2).collect::<Vec<_>>();
        std::process::exit(seeddesk_core::read_only_view::send(&arguments));
    }
    // Must run early while single-threaded using raw `args_os` (args carry paths): enters a user
    // namespace in Bubblewrap's place for every chat sandbox
    // (`workspace::CHAT_SANDBOX_ASSEMBLY_ARGUMENT`).
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(CHAT_SANDBOX_ASSEMBLY_ARGUMENT))
    {
        let arguments = std::env::args_os().skip(2).collect::<Vec<_>>();
        std::process::exit(chat_sandbox_assembly_main(&arguments));
    }
    // Must run before arguments are parsed as UTF-8 text (`workspace::ConfinedGit`): Git arguments
    // can carry non-UTF-8 paths.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(CONFINED_GIT_ARGUMENT)) {
        let arguments = std::env::args_os().skip(2).collect::<Vec<_>>();
        std::process::exit(confined_git_helper_main(&arguments));
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if matches!(
        arguments.first().map(String::as_str),
        Some(CODEX_CHECK | CODEX_WORKER)
    ) {
        let result = match arguments.as_slice() {
            [mode, cli] if mode == CODEX_CHECK => {
                check_codex_installation(std::path::Path::new(cli)).map(|version| {
                    println!("Codex {version} passed the isolated schema and native history check.")
                })
            }
            [mode, cli, known] if mode == CODEX_WORKER => {
                codex_worker(std::path::Path::new(cli), known)
            }
            _ => Err(anyhow::anyhow!(
                "Expected an absolute Codex executable path"
            )),
        };
        if let Err(error) = result {
            eprintln!("Codex compatibility check failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    // Claude Code starts this program before every tool call a chat runs;
    // it answers before anything of the Mutator starts.
    if let Some((status, refusal)) =
        command_guard::try_run_arguments(&arguments, io::stdin().lock())
    {
        if let Some(refusal) = refusal {
            eprintln!("{refusal}");
        }
        std::process::exit(status);
    }
    // Antigravity (`agy`) starts this program as a `PreToolUse` command hook;
    // it answers with a JSON decision object on stdout before Mutator starts.
    if arguments == [command_guard::GEMINI_HOOK_ARGUMENT] {
        let decision = command_guard::run_gemini_hook(io::stdin().lock());
        println!("{decision}");
        std::process::exit(0);
    }
    // A Quarantine sandbox starts this program as an in-sandbox loopback-to-Unix
    // proxy bridge before exec'ing the provider CLI; it runs before Mutator starts.
    if arguments.first().map(String::as_str) == Some(egress_proxy::EGRESS_BRIDGE_ARGUMENT) {
        let status = egress_proxy::run_bridge_cli(&arguments[1..]);
        std::process::exit(status);
    }
    // Git starts this program again as an Asset Repository's credential
    // helper; it answers before anything of the Mutator starts.
    if let Some(status) = seeddesk_asset_repositories::credentials::helper_main(&arguments) {
        std::process::exit(status);
    }
    run_command_line(arguments);
}

fn run_command_line(arguments: Vec<String>) {
    let launch_activation_token = take_activation_environment();
    guardian::take_guardian_host_environment();
    // Initialize the nonblocking sink before replacing Rust's default hook;
    // the default synchronously writes stderr and can deadlock a caught UI
    // panic behind a full journal pipe.
    let _ = diagnostic_sender();
    seeddesk_mutator_paint::set_diagnostic_sink(|line| {
        let _ = diagnostic_line(line);
    });
    std::panic::set_hook(Box::new(|info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        let location = info.location().map_or_else(
            || "unknown".to_owned(),
            |location| format!("{}:{}", location.file(), location.line()),
        );
        let _ = diagnostic_line(format!(
            "mutator_panic thread={:?} location={} reason={}\n",
            thread::current().name(),
            serde_json::to_string(&location).unwrap_or_default(),
            serde_json::to_string(payload).unwrap_or_default()
        ));
        // Release builds use `panic = "abort"`, terminating immediately when this hook returns;
        // wait briefly to flush diagnostics so the fault record is not lost.
        flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);
    }));
    if arguments == ["--seeddesk-build-id"] {
        println!("{}", build_id());
        return;
    }
    if let [argument] = arguments.as_slice() {
        if let Some(value) = argument.strip_prefix("--seeddesk-dependency-updates=") {
            let result = run_dependency_updates(value).and_then(|open_window| {
                if open_window {
                    run_application_role(|| run_mutator_guardian(launch_activation_token))
                } else {
                    Ok(())
                }
            });
            flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);
            if let Err(error) = result {
                eprintln!("SeedDesk could not process SeedDesk updates: {error:#}");
                std::process::exit(1);
            }
            return;
        }
        if let Some(value) = argument.strip_prefix("--seeddesk-rust-toolchain-upgrade=") {
            let result = run_rust_toolchain_upgrade(value).and_then(|open_window| {
                if open_window {
                    run_application_role(|| run_mutator_guardian(launch_activation_token))
                } else {
                    Ok(())
                }
            });
            flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);
            if let Err(error) = result {
                eprintln!("SeedDesk could not prepare the Rust upgrade: {error:#}");
                std::process::exit(1);
            }
            return;
        }
        if let Some(encoded) =
            argument.strip_prefix(seeddesk_ui::appearance::investigation::ARGUMENT_PREFIX)
        {
            match run_prepare_appearance_crash(encoded) {
                Ok(()) => return,
                Err(error) => {
                    eprintln!(
                        "SeedDesk Mutator could not prepare the automatic appearance investigation: {error:#}"
                    );
                    std::process::exit(1);
                }
            }
        }
        if let Some(encoded) = argument.strip_prefix(MUTATOR_APPLICATION_CRASH_ARGUMENT_PREFIX) {
            match run_prepare_application_crash(encoded) {
                Ok(()) => return,
                Err(error) => {
                    eprintln!(
                        "SeedDesk Mutator could not prepare the automatic crash investigation: {error:#}"
                    );
                    std::process::exit(1);
                }
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(BUILD_BROKER_CLIENT_ARGUMENT) {
        // Each option is a typed property of the same acceptance request.
        // Keep-going continues independent pending work after a failure;
        // it never changes the failed verdict or selects additional jobs.
        let mut requested = AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance);
        for option in &arguments[1..] {
            match option.as_str() {
                "--fresh" if !requested.fresh => requested.fresh = true,
                "--profile" if !requested.profile => requested.profile = true,
                "--keep-going" if !requested.keep_going => requested.keep_going = true,
                _ => {
                    eprintln!("usage: {BUILD_BROKER_CLIENT_ARGUMENT} [--fresh] [--profile] [--keep-going]");
                    std::process::exit(2);
                }
            }
        }
        match run_build_broker_request_from_env(requested) {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Mutator build client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some("--seeddesk-mutator-flake-gate-client") {
        // Keep-going continues independent runs after a failure; any
        // failed run still fails the Flake Gate.
        let mut requested = AuthenticatedBuildRequest::plain(BuildRequestKind::FlakeGate);
        match &arguments[1..] {
            [] => {}
            [option] if option == "--keep-going" => requested.keep_going = true,
            _ => {
                eprintln!("usage: --seeddesk-mutator-flake-gate-client [--keep-going]");
                std::process::exit(2);
            }
        }
        match run_build_broker_request_from_env(requested) {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Flake Gate client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments == [VM_BUILD_BROKER_CLIENT_ARGUMENT] {
        match run_build_broker_client_from_env(vm_lab_request_from_env()) {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Mutator VM lab build client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(VM_TEST_BROKER_CLIENT_ARGUMENT) {
        // The mode, then the case unless the next argument is already one of
        // the `NAME=value` selections a workspace's makefile hands on.
        let selection = match arguments.as_slice() {
            [_, mode, rest @ ..] => VmTestMode::parse(mode)
                .context("VM mode must be one of: vkms, full, desktop, mutator")
                .and_then(|mode| {
                    let (case, assignments) = match rest {
                        [case, assignments @ ..] if !case.contains('=') => (
                            Some(VmTestCase::parse(case).context(
                                "VM case must use at most 64 lowercase letters, digits, and internal hyphens",
                            )?),
                            assignments,
                        ),
                        assignments => (None, assignments),
                    };
                    let selection = VmTestSelection::from_assignments(
                        assignments.iter().map(String::as_str),
                        case.as_ref(),
                    )?;
                    Ok((mode, case, selection))
                }),
            _ => Err(anyhow::anyhow!(
                "usage: {VM_TEST_BROKER_CLIENT_ARGUMENT} vkms|full|desktop|mutator [case-name] [VM_REPEAT=count] [VM_REPEAT_FIRST=index] [VM_PROFILE=name] [VM_SEED=hex] [VM_REVISION=commit]"
            )),
        };
        match selection.and_then(|(mode, case, selection)| {
            run_focused_vm_broker_client_from_env(mode, case, selection)
        }) {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Mutator focused VM test client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(FRESH_INSTALL_BROKER_CLIENT_ARGUMENT) {
        let request = FreshInstallArguments::parse(arguments[1..].to_vec())
            .context("fresh-install arguments are empty, oversized or contain an internal option")
            .and_then(|fresh_install| {
                run_build_broker_request_from_env(AuthenticatedBuildRequest {
                    fresh_install: Some(fresh_install),
                    ..AuthenticatedBuildRequest::plain(BuildRequestKind::FreshInstall)
                })
            });
        match request {
            Ok(status) => exit_with_raw_status(status),
            Err(error) => {
                eprintln!("SeedDesk Mutator fresh-install client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    // `make focused CMD=...`: the command line is one argument, judged here
    // exactly as the broker judges it, so a malformed one never connects.
    if arguments.first().map(String::as_str) == Some(FOCUSED_COMMAND_BROKER_CLIENT_ARGUMENT) {
        let command = match arguments.as_slice() {
            [_, line, flag, manifest] if flag == "--inputs" => (|| {
                let command = FocusedCommand::parse(line).context("the command line must say something, hold no NUL and be at most 4096 bytes")?;
                let workspace = std::env::var_os("SEEDDESK_MUTATOR_WORKSPACE")
                    .map(std::path::PathBuf::from).context("diagnostic inputs require this chat's workspace")?;
                command.with_inputs(gate::diagnostic_inputs::DiagnosticInputs::read(&workspace, manifest)?)
            })(),
            [_, line] => FocusedCommand::parse(line).with_context(|| {
                format!(
                    "the command line must say something, hold no NUL and be at most {FOCUSED_COMMAND_MAX_BYTES} bytes"
                )
            }),
            _ => Err(anyhow::anyhow!(
                "usage: {FOCUSED_COMMAND_BROKER_CLIENT_ARGUMENT} COMMAND-LINE"
            )),
        };
        match command.and_then(run_focused_command_broker_client_from_env) {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Mutator focused command client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    // `make gate-info`: what this chat's range is offered, answered by the
    // chat's own host from the inspection its window makes.
    if arguments.first().map(String::as_str) == Some(OFFER_BROKER_CLIENT_ARGUMENT) {
        let format = match &arguments[1..] {
            [] => Ok(OfferFormat::Human),
            [option] if option == "--json" => Ok(OfferFormat::Json),
            _ => Err(anyhow::anyhow!(
                "usage: {OFFER_BROKER_CLIENT_ARGUMENT} [--json]"
            )),
        };
        match format.and_then(run_offer_client_from_env) {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Mutator offer client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    // `scripts/sdscheduler_client.py` in a chat's sandbox: one read-only
    // SDScheduler question, which the chat's build broker forwards.
    if arguments.first().map(String::as_str) == Some(SCHEDULER_QUERY_CLIENT_ARGUMENT) {
        if arguments.len() != 1 {
            eprintln!("usage: {SCHEDULER_QUERY_CLIENT_ARGUMENT} < question.json");
            std::process::exit(2);
        }
        match run_scheduler_query_client_from_env() {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Mutator SDScheduler question failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    // `make standing-closure`: the running walk over committed revisions of
    // the checkout it starts in. It reads Git and asks no broker.
    if arguments.first().map(String::as_str) == Some(STANDING_CLOSURE_ARGUMENT) {
        match run_standing_closure_cli(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator could not read the standing closure: {error:#}");
                std::process::exit(1);
            }
        }
    }
    // `make sandbox-sweep`: from a host terminal, every Test Job once in the
    // exact sandbox a chat's gate gets, kept going past every failure.
    if arguments.first().map(String::as_str) == Some(sandbox_sweep::SANDBOX_SWEEP_ARGUMENT) {
        match sandbox_sweep::run_sandbox_sweep_cli(&arguments[1..]) {
            Ok(status) => std::process::exit(status),
            Err(error) => {
                eprintln!("SeedDesk Mutator could not run the sandbox sweep: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(TEST_ALL_PROFILE_BROKER_CLIENT_ARGUMENT) {
        let kind = match arguments.as_slice() {
            [_] => Ok(BuildRequestKind::TestAllProfile(TestAllProfileMode::Light)),
            [_, mode] if mode == "light" => {
                Ok(BuildRequestKind::TestAllProfile(TestAllProfileMode::Light))
            }
            [_, mode] if mode == "heavy" => {
                Ok(BuildRequestKind::TestAllProfile(TestAllProfileMode::Heavy))
            }
            _ => Err(anyhow::anyhow!(
                "usage: {TEST_ALL_PROFILE_BROKER_CLIENT_ARGUMENT} [light|heavy]"
            )),
        };
        match kind.and_then(run_build_broker_client_from_env) {
            Ok(raw_status) => exit_with_raw_status(raw_status),
            Err(error) => {
                eprintln!("SeedDesk Mutator test-all profile client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(SOAK_CLIENT_ARGUMENT) {
        match run_soak_client_from_env(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator flake-soak client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(PREPARE_CHAT_CLIENT_ARGUMENT) {
        match run_prepare_chat_client(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator prepare-chat client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(PREPARE_CHAT_CLI_ARGUMENT) {
        match run_prepare_chat_cli(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator could not prepare the chat: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(MESSAGE_CHAT_CLI_ARGUMENT) {
        match run_message_chat_cli(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator could not message the chat: {error:#}");
                std::process::exit(1);
            }
        }
    }
    // What the prepare-chat command's --fork hands its chat to once it has
    // returned: nothing else starts this mode.
    if arguments == [TERMINAL_FORK_HELPER_ARGUMENT] {
        match run_terminal_fork_helper() {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator could not make the forked chat: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(launch_restart::LAUNCH_RESTART_CLI_ARGUMENT) {
        match launch_restart::run_launch_restart_cli(&arguments[1..]) {
            Ok(true) => return,
            Ok(false) => std::process::exit(launch_restart::LAUNCH_RESTART_UNHELD_EXIT),
            Err(error) => {
                eprintln!(
                    "SeedDesk Mutator could not ask for its working chats to be continued: {error:#}"
                );
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(asset_repositories::gates::HOST_INPUT_ARGUMENT)
    {
        match asset_repositories::gates::run_host_input_cli(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator could not name the asset repositories: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(SEND_PICTURE_CLIENT_ARGUMENT) {
        match run_send_picture_client(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator could not send the picture: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments.first().map(String::as_str) == Some(DIAGNOSTIC_PORTAL_CLIENT_ARGUMENT) {
        match run_diagnostic_portal_client_from_env(&arguments[1..]) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator diagnostic client failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    // Per-provider MCP proxy: validates stdio calls against the declared contract and forwards via
    // this chat's credentialed portal, conferring no extra privilege if invoked manually.
    if arguments == [vm_bridge::VM_BRIDGE_CLIENT_ARGUMENT] {
        match vm_bridge::run_vm_bridge_from_env() {
            Ok(()) => return,
            Err(error) => {
                eprintln!("SeedDesk Mutator VM bridge failed: {error:#}");
                std::process::exit(1);
            }
        }
    }
    if arguments == [NOTEPAD_REVIEW_ARGUMENT] {
        if let Err(error) = frontend::open_notepad_review(launch_activation_token) {
            eprintln!("Could not open Notepad: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    let loaded_vm_screen = match arguments.as_slice() {
        [argument] if argument == VM_SCREEN_WINDOW_ARGUMENT => {
            Some(read_vm_screen_window_request())
        }
        _ => None,
    };
    let vm_screen_window = match loaded_vm_screen {
        Some(Ok(request)) => Some(request),
        Some(Err(error)) => {
            eprintln!("SeedDesk VM viewer failed: {error:#}");
            std::process::exit(1);
        }
        None => None,
    };
    let result = if arguments.is_empty() {
        run_application_role(|| run_mutator_guardian(launch_activation_token))
    } else if let [argument] = arguments.as_slice() {
        if let Some(identity) = argument.strip_prefix("--seeddesk-mutator-recover=") {
            run_application_role(|| {
                guardian::run_mutator_guardian_recovery(launch_activation_token, Some(identity))
            })
        } else if argument == MUTATOR_CHAT_HOST_ARGUMENT {
            run_application_role(run_mutator_chat_host)
        } else if argument == MUTATOR_FRONTEND_ARGUMENT {
            run_application_role(|| {
                set_mutator_frontend_comm()
                    .and_then(|()| run(vm_screen_window, launch_activation_token))
            })
        } else if vm_screen_window.is_some() {
            run_application_role(|| run(vm_screen_window, launch_activation_token))
        } else {
            Err(anyhow::anyhow!(
                "unknown SeedDesk Mutator arguments: {arguments:?}"
            ))
        }
    } else if vm_screen_window.is_some() {
        run_application_role(|| run(vm_screen_window, launch_activation_token))
    } else {
        Err(anyhow::anyhow!(
            "unknown SeedDesk Mutator arguments: {arguments:?}"
        ))
    };
    if let Err(error) = result {
        // The guardian can only replace a failed frontend after exit; bound the diagnostic flush so
        // a full journal/stderr pipe cannot wedge the process.
        let _ = diagnostic_line(format!("SeedDesk Mutator failed: {error:#}\n"));
        flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);
        std::process::exit(1);
    }
    // Returning from `main` never joins the writer thread either, so an
    // orderly departure states its reason on the same terms as a fatal one.
    flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);
}

/// Machine clients above own stdout and stderr as their reply streams. Only
/// a process entering a long-lived application role publishes this marker.
fn run_application_role(role: impl FnOnce() -> Result<()>) -> Result<()> {
    let _ = diagnostic_line(format!(
        "mutator_process_started pid={}\n",
        std::process::id()
    ));
    role()
}

/// Shared by painting and the source inspector so inspected speaker names match the exact string
/// drawn above each bubble (including queued, gate, and instruction labels).
fn message_speaker_label(chat: &Chat, message: &ChatMessage, standing: MessageStanding) -> String {
    match message.speaker {
        Speaker::User => {
            // Sent-but-undelivered messages (including a sent opening still in `Prepared`) show
            // `You · queued` because faded text alone cannot distinguish waiting-to-send from
            // waiting-for-delivery.
            if standing == MessageStanding::Queued
                || (standing == MessageStanding::Prepared && chat.opening_on_its_way)
            {
                "You · queued".to_owned()
            } else {
                "You".to_owned()
            }
        }
        Speaker::System | Speaker::Failure => {
            if let Some(kind) = gate_bubble_kind(message) {
                kind.speaker_label().to_owned()
            } else if is_progress_line(message) {
                format!("{} · progress", chat.progress_voice_label(message))
            } else {
                "Mutator".to_owned()
            }
        }
        Speaker::Instruction => {
            // Named for both ends on purpose: this window wrote it, and the
            // agent was given it. Neither half is guessable from the other.
            "Mutator → agent".to_owned()
        }
        Speaker::Agent => chat.message_voice_label(message),
    }
}

#[cfg(test)]
pub(crate) mod tests_prelude {
    pub(crate) use super::*;
    pub(crate) use crate::markdown;
    pub(crate) use crate::markdown::{Decoration, Emphasis};
    pub(crate) use seeddesk_mutator_backend::tests_prelude::*;
    pub(crate) use seeddesk_ui::hover_tint_channel;
    pub(crate) use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, RepeatInfo};

    pub(crate) fn test_deadline(nominal: Duration) -> Instant {
        seeddesk_test_seal::hang_guard::deadline(test_budget(nominal))
    }

    pub(crate) fn recv_within<T>(receiver: &seeddesk_wait::Receiver<T>, budget: Duration) -> T {
        let deadline = seeddesk_test_seal::hang_guard::deadline(budget);
        receiver
            .recv_within(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .expect("wait for a message")
            .expect("the channel's senders are gone")
            .expect("no message arrived in time")
    }

    pub(crate) fn run_sandboxed(
        workspace: &ChatWorkspace,
        executable: &str,
        arguments: &[&str],
    ) -> bool {
        run_sandboxed_with_policy_clock(
            workspace,
            executable,
            arguments,
            false,
            seeddesk_test_seal::hang_guard::now,
        )
    }

    pub(crate) fn run_sandboxed_until_success(
        workspace: &ChatWorkspace,
        executable: &str,
        arguments: &[&str],
    ) -> bool {
        run_sandboxed_with_policy_clock(
            workspace,
            executable,
            arguments,
            true,
            seeddesk_test_seal::hang_guard::now,
        )
    }

    pub(crate) fn fake_codex_app_server(directory: &Path, limits: &str) -> PathBuf {
        fake_codex_app_server_with(
            directory,
            limits,
            seeddesk_test_seal::descriptors::write_executable,
        )
    }

    pub(crate) fn key(keysym: Keysym, utf8: Option<&str>) -> KeyEvent {
        KeyEvent {
            time: 0,
            raw_code: 0,
            keysym,
            utf8: utf8.map(str::to_owned),
        }
    }

    /// The schedule SeedDesk announces: a repetition after 600ms, then 25 a
    /// second.
    pub(crate) fn schedule() -> RepeatSchedule {
        RepeatSchedule::from_info(RepeatInfo::Repeat {
            rate: NonZeroU32::new(25).expect("25 is not zero"),
            delay: 600,
        })
        .expect("an announced rate repeats")
    }

    pub(crate) fn chat() -> Chat {
        Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus))
    }

    pub(crate) fn test_manager_detail_layout() -> ManagerDetailLayout {
        ManagerDetailLayout {
            body: Area {
                x: 260,
                y: 206,
                width: 690,
                height: 494,
            },
            text_width: 600,
            rows: 24,
        }
    }

    pub(crate) fn plain_line(text: &str) -> markdown::Line {
        markdown::Line {
            shaped: None,
            runs: vec![markdown::Run {
                range: 0..text.len(),
                emphasis: Emphasis::default(),
                link: None,
                x: 0,
            }],
            text: text.to_owned(),
            size: message_text_size(),
            height: message_line_height(),
            baseline: message_text_baseline(),
            width: 0,
            decoration: None,
            code: None,
            diagram: None,
            continuation: false,
            table: false,
        }
    }

    pub(crate) fn band() -> (i32, i32) {
        (
            content_top(),
            720 - input_area_height() - TRANSCRIPT_BOTTOM_GAP,
        )
    }

    pub(crate) fn layout_from_base(base: usize, heights: &[i32]) -> TranscriptLayout {
        let (band_top, band_bottom) = band();
        let mut layout = TranscriptLayout {
            blocks: heights
                .iter()
                .map(|height| MessageBlock {
                    message: unsaid_message("recorded").into(),
                    standing: MessageStanding::Recorded,
                    lines: vec![plain_line("recorded")].into(),
                    inlays: Vec::new().into(),
                    line_offsets: vec![0].into(),
                    shortened: false,
                    bubble_width: 130,
                    bubble_height: height - 28,
                    block_height: *height,
                    activity_after: None,
                    offers_template: false,
                })
                .collect(),
            base,
            picture_sources: TranscriptPictureSources::default(),
            prepared_hint: None,
            provider_activity: None,
            background_tasks: None,
            thinking: false,
            band_top,
            band_bottom,
            total_height: 0,
            flow: seeddesk_ui::ViewportFlow::default(),
            line_starts: Box::new([]),
            loading: false,
        };
        layout.rebuild_flow();
        layout
    }

    pub(crate) fn layout_from(heights: &[i32]) -> TranscriptLayout {
        layout_from_base(0, heights)
    }

    pub(crate) fn layout_with_message(
        message: &ChatMessage,
        height: i32,
        thinking: bool,
    ) -> TranscriptLayout {
        let (band_top, band_bottom) = band();
        let mut layout = TranscriptLayout {
            blocks: vec![MessageBlock {
                message: message.clone().into(),
                standing: MessageStanding::Recorded,
                lines: vec![plain_line("thinking about it")].into(),
                inlays: Vec::new().into(),
                line_offsets: vec![0].into(),
                shortened: false,
                bubble_width: 130,
                bubble_height: height - 28,
                block_height: height,
                activity_after: None,
                offers_template: false,
            }],
            base: 0,
            picture_sources: TranscriptPictureSources::default(),
            prepared_hint: None,
            provider_activity: None,
            background_tasks: None,
            thinking,
            band_top,
            band_bottom,
            total_height: 0,
            flow: seeddesk_ui::ViewportFlow::default(),
            line_starts: Box::new([]),
            loading: false,
        };
        layout.rebuild_flow();
        layout
    }

    pub(crate) fn answered(text: &str) -> Chat {
        let mut chat = chat();
        chat.messages.push(ChatMessage {
            speaker: Speaker::Agent,
            text: text.to_owned(),
            item_id: None,
            model: None,
            at_unix_ms: None,
        });
        chat
    }

    pub(crate) fn transcript_of(chat: &Chat, font: &Font) -> Arc<TranscriptLayout> {
        layout_transcript(
            font,
            chat,
            DEFAULT_SIDEBAR_WIDTH,
            i32::try_from(INITIAL_WIDTH).unwrap(),
            i32::try_from(INITIAL_HEIGHT).unwrap(),
            content_top(),
            false,
            None,
            1,
            1.0,
        )
    }

    pub(crate) fn drawn_line_background(
        line: &markdown::Line,
        width: i32,
    ) -> Vec<Vec<(u8, u8, u8)>> {
        let font = test_font();
        let bubble = Color(45, 49, 61);
        let height = line.height;
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        fill_rect(&mut canvas, 0, 0, width, height, bubble);
        draw_line_background(
            &mut canvas,
            &font,
            line,
            &[],
            0,
            0,
            bubble,
            i32::MIN,
            i32::MAX,
        );
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|column| {
                        let index = ((row * width + column) * 4) as usize;
                        (pixels[index + 2], pixels[index + 1], pixels[index])
                    })
                    .collect()
            })
            .collect()
    }

    pub(crate) fn two_row_settings_layout() -> SettingsLayout {
        let probe_height = 700;
        let probe = settings_layout(DEFAULT_SIDEBAR_WIDTH, 980, probe_height, 100, 5, 0);
        let row_step = settings_mount_row_height() + SETTINGS_MOUNT_ROW_GAP;
        let height = probe_height - probe.body.height + 2 * row_step;
        let layout = settings_layout(DEFAULT_SIDEBAR_WIDTH, 980, height, 100, 5, 0);
        assert_eq!(layout.capacity, 2, "the tested panel draws two rows");
        layout
    }

    pub(crate) fn drawn_run(text: &str, emphasis: Emphasis) -> Vec<Vec<u8>> {
        let font = test_font();
        let (width, height) = (200, 40);
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        draw_emphasized_text(
            &mut canvas,
            &font,
            10,
            30,
            text,
            message_text_size(),
            Color(255, 255, 255),
            emphasis,
            i32::MIN,
            i32::MAX,
        );
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|column| pixels[((row * width + column) * 4 + 2) as usize])
                    .collect()
            })
            .collect()
    }

    pub(crate) fn painted_red_channel(
        width: i32,
        height: i32,
        draw: impl Fn(&mut Canvas<'_>),
    ) -> Vec<Vec<u8>> {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        draw(&mut canvas);
        let canvas = pixels;
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| canvas[((y * width + x) * 4 + 2) as usize])
                    .collect()
            })
            .collect()
    }

    pub(crate) use seeddesk_mutator_paint::test_support::{painted_red_channel_at, test_font};

    /// What the shared-memory pool really allocates for a frame of this many
    /// bytes: `SlotPool::new_slot` rounds every slot up to a multiple of 64.
    pub(crate) const fn padded_slot_length(frame_len: usize) -> usize {
        (frame_len + 63) & !63
    }

    /// A frame is drawn into a canvas that is longer than it is, which is what
    /// a freshly created buffer hands out. Drawing past the rows is what an
    /// equal-length canvas demanded, and it ended the process.
    #[test]
    fn a_frame_takes_the_rows_of_a_canvas_the_pool_padded() {
        // 1058x701 logical at scale 2: the size the window was being dragged
        // through when the padded canvas aborted the Mutator.
        let frame_len = 2116 * 1402 * 4;
        assert_eq!(
            padded_slot_length(frame_len) - frame_len,
            32,
            "this window size is exactly the one whose rows the pool pads"
        );

        let bytes = 4 * 3 * 4;
        let mut canvas = vec![0x5E_u8; padded_slot_length(bytes)];
        assert!(canvas.len() > bytes, "the canvas must be padded");
        frame_rows(&mut canvas, bytes).unwrap().fill(0xA5);
        assert!(
            canvas[..bytes].iter().all(|byte| *byte == 0xA5),
            "the rows carry the frame"
        );
        assert!(
            canvas[bytes..].iter().all(|byte| *byte == 0x5E),
            "the padding after the rows belongs to no pixel and stays untouched"
        );
    }

    #[test]
    fn a_frame_takes_a_canvas_that_is_exactly_its_rows() {
        let bytes = 4 * 3 * 4;
        let mut canvas = vec![0_u8; bytes];
        assert_eq!(frame_rows(&mut canvas, bytes).unwrap().len(), bytes);
    }

    #[test]
    fn a_canvas_shorter_than_the_frame_is_reported_not_fatal() {
        let mut canvas = vec![0_u8; 32];
        let error = frame_rows(&mut canvas, 64).unwrap_err();
        assert!(
            format!("{error:#}").contains("cannot hold a frame"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn clipping_a_giant_bubble_visits_only_viewport_rows() {
        assert_eq!(
            clipped_local_rows(-2_000_000, 4_000_000, 100, 700),
            2_000_100..2_000_700,
            "a giant message crossing the screen contributes only its 600 visible rows"
        );
        assert_eq!(
            clipped_local_rows(-2_000_000, 100, 100, 700),
            100..100,
            "a giant block wholly above the clip performs no row work"
        );
    }

    #[test]
    fn a_rounded_corner_fades_instead_of_stepping() {
        let white = Color(255, 255, 255);
        let rows = painted_red_channel(24, 16, |canvas| {
            rounded_rect(canvas, 0, 0, 24, 16, 6, white);
        });
        assert!(
            rows.iter().flatten().any(|value| (1..255).contains(value)),
            "a rounded corner must leave partly covered pixels behind"
        );
        for row in &rows[6..10] {
            assert_eq!(row[0], 255, "a straight left edge must not be softened");
            assert_eq!(row[23], 255, "a straight right edge must not be softened");
        }
        assert_eq!(rows[0][6..18], [255; 12], "a straight top edge stays crisp");
        assert_eq!(
            rows[15][6..18],
            [255; 12],
            "a straight bottom edge stays crisp"
        );
        assert_eq!(rows[0][0], 0);
        let diagonal = (0..6).map(|step| rows[step][step]).collect::<Vec<_>>();
        assert!(
            diagonal.windows(2).all(|pair| pair[0] <= pair[1]) && diagonal[5] == 255,
            "the corner arc must ramp up to solid: {diagonal:?}"
        );
    }

    #[test]
    fn the_generic_button_hover_uses_the_shared_tint_and_stays_in_its_box() {
        let rows = painted_red_channel(20, 12, |canvas| {
            let empty = Area {
                x: 0,
                y: 0,
                width: -2,
                height: 1,
            };
            tint_rounded_area(canvas, empty, 3, empty);
            let button = Area {
                x: 3,
                y: 2,
                width: 12,
                height: 8,
            };
            tint_rounded_area(canvas, button, 3, button);
        });
        assert_eq!(rows[5][8], hover_tint_channel(0));
        assert_eq!(rows[0][0], 0);
        assert_eq!(rows[2][3], 0, "the rounded corner stays transparent");
        assert!(
            rows.iter()
                .flatten()
                .any(|value| (1..hover_tint_channel(0)).contains(value)),
            "the rounded edge is antialiased"
        );
    }

    /// The lift over a capsule must end on the capsule's own arc. A lift of
    /// a fixed, smaller rounding reached past it and lit the background at
    /// each corner as a second, squarer outline behind the button.
    #[test]
    fn the_hover_lift_over_a_pill_leaves_the_background_past_its_arc_alone() {
        let button = Area {
            x: 0,
            y: 0,
            width: 60,
            height: 20,
        };
        let rows = painted_red_channel(60, 20, |canvas| {
            tint_rounded_area(canvas, button, button.height / 2, button);
        });
        assert_eq!(rows[10][30], hover_tint_channel(0));
        assert!(rows[10][0] > 0, "the waist reaches the edge");
        // The pixels a rounding of six would have lit stay untouched: they
        // are outside the arc, on the background the button is drawn over.
        for (x, y) in [
            (2, 1),
            (1, 2),
            (57, 1),
            (58, 2),
            (2, 18),
            (1, 17),
            (57, 18),
            (58, 17),
        ] {
            assert_eq!(
                rows[y][x], 0,
                "({x}, {y}) is past the arc and stays background"
            );
        }
        assert_eq!(rows[0][0], 0);
        assert_eq!(rows[19][59], 0);
    }

    /// A control cut by the conversation band, or a row whose other end is a
    /// sibling control, is drawn cut straight there; its lift must be too,
    /// instead of rounding a corner off in the middle of the control.
    #[test]
    fn the_hover_lift_is_cut_straight_at_its_clip_and_rounded_elsewhere() {
        let button = Area {
            x: 2,
            y: 2,
            width: 40,
            height: 16,
        };
        let clip = Area {
            x: 2,
            y: 2,
            width: 24,
            height: 16,
        };
        let rows = painted_red_channel(48, 20, |canvas| {
            tint_rounded_area(canvas, button, 8, clip);
        });
        assert_eq!(rows[2][2], 0, "the left corner stays rounded");
        assert!(rows[10][2] > 0, "the left edge is lifted");
        for (y, row) in rows.iter().enumerate().take(18).skip(2) {
            assert_eq!(row[25], hover_tint_channel(0), "row {y} reaches the cut");
            assert_eq!(row[26], 0, "row {y} stops at the cut");
        }
        assert_eq!(rows[10][40], 0, "the button's far end is outside the clip");
    }

    #[test]
    fn a_radius_past_half_the_shorter_side_draws_a_capsule_not_a_bite() {
        // Every row must still hold at least one covered pixel: an over-large
        // radius rounds down to the largest circle that fits, and never eats
        // into the middle of the shape.
        let rows = painted_red_channel(12, 40, |canvas| {
            rounded_rect(canvas, 0, 0, 12, 40, 400, Color(255, 255, 255));
        });
        assert!(rows.iter().all(|row| row.iter().any(|value| *value > 0)));
        assert_eq!(rows[20], vec![255; 12], "the waist must be full width");
    }

    #[test]
    fn content_that_fits_its_band_shows_no_scrollbar() {
        assert_eq!(scrollbar_thumb(400, 5, 8, 0), None);
        assert_eq!(scrollbar_thumb(400, 8, 8, 0), None);
        assert_eq!(
            scrollbar_thumb(0, 20, 8, 0),
            None,
            "no track leaves no thumb"
        );
    }

    #[test]
    fn the_thumb_spans_the_visible_share_and_travels_the_whole_track() {
        assert_eq!(
            scrollbar_thumb(400, 800, 200, 0),
            Some((0, 100)),
            "a quarter on screen is a quarter of the track, held at its start"
        );
        assert_eq!(
            scrollbar_thumb(400, 800, 200, 300),
            Some((150, 100)),
            "half way through the overflow is half way down the travel"
        );
        assert_eq!(
            scrollbar_thumb(400, 800, 200, 600),
            Some((300, 100)),
            "the newest position parks the thumb on the track's end"
        );
    }

    #[test]
    fn a_long_conversation_still_shows_a_visible_thumb() {
        assert_eq!(
            scrollbar_thumb(400, 1_000_000, 200, 0),
            Some((0, SCROLLBAR_MIN_THUMB))
        );
    }

    #[test]
    fn an_offset_past_either_end_keeps_the_thumb_inside_the_track() {
        assert_eq!(
            scrollbar_thumb(400, 800, 200, 5_000),
            Some((300, 100)),
            "an offset past the end must not push the thumb out of the track"
        );
        assert_eq!(
            scrollbar_thumb(400, 800, 200, -5_000),
            Some((0, 100)),
            "an offset before the start must not pull the thumb above the track"
        );
    }

    fn test_scrollbar(track_height: i32, total: i64, visible: i64, offset: i64) -> Scrollbar {
        Scrollbar {
            x: 0,
            track_top: 0,
            track_height,
            total,
            visible,
            offset,
        }
    }

    #[test]
    fn a_press_takes_the_thumb_by_the_place_on_it_that_was_pressed() {
        let bar = Scrollbar {
            x: 100,
            track_top: 50,
            ..test_scrollbar(400, 800, 200, 200)
        };
        let (thumb_top, thumb_height) = bar.thumb().expect("the content overflows its band");
        let column = f64::from(bar.x + scrollbar_width() / 2);
        let top = f64::from(bar.track_top + thumb_top);
        assert_eq!(
            bar.press((column, top + 7.0)),
            Some(ScrollbarPress::Thumb { grip: 7.0 }),
            "the thumb travels holding the point it was taken by"
        );
        assert_eq!(
            bar.press((column, top)),
            Some(ScrollbarPress::Thumb { grip: 0.0 })
        );
        assert_eq!(
            bar.press((column, top - 1.0)),
            Some(ScrollbarPress::Track(-1)),
            "the track above the thumb moves back toward the start"
        );
        assert_eq!(
            bar.press((column, top + f64::from(thumb_height))),
            Some(ScrollbarPress::Track(1)),
            "the track below it moves on toward the end"
        );
        assert_eq!(
            bar.visible, 200,
            "and each of those moves one bandful of what is on screen"
        );
    }

    #[test]
    fn a_press_reaches_a_little_past_the_drawn_track_and_no_further() {
        let bar = Scrollbar {
            x: 100,
            track_top: 50,
            ..test_scrollbar(400, 800, 200, 0)
        };
        let row = f64::from(bar.track_top + 4);
        assert!(bar
            .press((f64::from(bar.x - SCROLLBAR_GRIP), row))
            .is_some());
        assert!(bar
            .press((
                f64::from(bar.x + scrollbar_width() + SCROLLBAR_GRIP - 1),
                row
            ))
            .is_some());
        assert_eq!(
            bar.press((f64::from(bar.x - SCROLLBAR_GRIP - 1), row)),
            None,
            "a press beside the grip belongs to whatever is drawn there"
        );
        assert_eq!(
            bar.press((f64::from(bar.x + scrollbar_width() + SCROLLBAR_GRIP), row)),
            None
        );
        let column = f64::from(bar.x);
        assert_eq!(
            bar.press((column, f64::from(bar.track_top - 1))),
            None,
            "the track's ends bound it as strictly as its sides"
        );
        assert_eq!(
            bar.press((column, f64::from(bar.track_top + bar.track_height))),
            None
        );
        assert_eq!(
            bar.press((f64::NAN, row)),
            None,
            "a position that is not a number lands nowhere"
        );
        assert_eq!(bar.press((column, f64::INFINITY)), None);
    }

    #[test]
    fn a_band_that_fits_offers_nothing_to_press() {
        let bar = test_scrollbar(400, 5, 8, 0);
        assert_eq!(bar.thumb(), None, "nothing is drawn while the content fits");
        for row in [0, 40, 399] {
            assert_eq!(
                bar.press((f64::from(bar.x), f64::from(row))),
                None,
                "a scrollbar no one can see must take no press either"
            );
        }
    }

    #[test]
    fn the_thumb_leaves_the_content_where_it_was_carried_to() {
        let bar = test_scrollbar(400, 800, 200, 0);
        assert_eq!(bar.thumb(), Some((0, 100)));
        assert_eq!(bar.offset_at(0.0), 0);
        assert_eq!(
            bar.offset_at(150.0),
            300,
            "half way down the travel is half way through the overflow"
        );
        assert_eq!(
            bar.offset_at(300.0),
            600,
            "the track's end is the end of the content"
        );
        assert_eq!(
            bar.offset_at(-40.0),
            0,
            "a thumb carried above the track stops at the start"
        );
        assert_eq!(
            bar.offset_at(4_000.0),
            600,
            "and one carried past its end stops at the end"
        );
        assert_eq!(
            bar.offset_at(f64::NAN),
            0,
            "a position that is not a number moves nothing"
        );
    }

    #[test]
    fn taking_the_thumb_without_carrying_it_anywhere_leaves_it_where_it_stood() {
        for offset in [0, 1, 137, 599, 600] {
            let bar = test_scrollbar(400, 800, 200, offset);
            let (thumb_top, _) = bar.thumb().expect("the content overflows its band");
            let landed = Scrollbar {
                offset: bar.offset_at(f64::from(thumb_top)),
                ..bar
            };
            assert_eq!(
                landed.thumb(),
                bar.thumb(),
                "a press that carries the thumb nowhere must not shift it"
            );
        }
    }

    #[test]
    fn a_thumb_with_nowhere_to_travel_leaves_the_content_alone() {
        // A track shorter than the shortest thumb is filled by it, so there is
        // no travel to read a position off.
        let bar = test_scrollbar(20, 800, 200, 40);
        assert_eq!(bar.thumb(), Some((0, 20)));
        assert_eq!(bar.offset_at(0.0), 40);
        assert_eq!(bar.offset_at(500.0), 40);
    }

    #[test]
    fn the_chat_list_scrollbar_takes_no_column_a_row_claims() {
        let listed = (0..40).collect::<Vec<_>>();
        let capacity = sidebar_chat_capacity(INITIAL_HEIGHT, false);
        assert!(
            capacity < listed.len(),
            "the list must overflow to show a scrollbar"
        );
        let bar = chat_list_scrollbar(
            DEFAULT_SIDEBAR_WIDTH,
            i32::try_from(INITIAL_HEIGHT).unwrap(),
            listed.len(),
            0,
            false,
        );
        let grip = bar.grip_area();
        assert!(bar
            .press((f64::from(bar.x), f64::from(chat_list_top(false) + 4)))
            .is_some());
        for x in grip.x..grip.x + grip.width {
            assert_eq!(
                sidebar_target(
                    (f64::from(x), f64::from(chat_list_top(false) + 4)),
                    DEFAULT_SIDEBAR_WIDTH,
                    INITIAL_HEIGHT,
                    0,
                    &listed,
                    false,
                ),
                None,
                "column {x} of the scrollbar's grip is a chat row's as well"
            );
        }
        assert!(
            grip.x + grip.width <= DEFAULT_SIDEBAR_WIDTH,
            "the grip must stay inside the sidebar it scrolls"
        );
    }

    #[test]
    fn the_conversation_scrollbar_stands_clear_of_the_bubbles() {
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let layout = layout_from(&[4_000]);
        let bar = layout.scrollbar(width, TranscriptScroll::Newest);
        let grip = bar.grip_area();
        assert_eq!(
            (grip.y, grip.height),
            (layout.band_top, layout.band_bottom - layout.band_top)
        );
        assert!(
            grip.x >= width - 34,
            "the grip must stay right of where a reader's own bubble ends"
        );
        assert!(grip.x + grip.width <= width, "and inside the window");
        assert!(bar
            .press((f64::from(bar.x), f64::from(layout.band_top + 4)))
            .is_some());
    }

    #[test]
    fn a_conversation_that_fits_its_band_offers_neither_end() {
        assert_eq!(
            jumps_of(&[120], TranscriptScroll::Newest),
            TranscriptEnd::ALL.map(|end| (end, None)),
            "nothing is off screen, so there is nowhere either control could lead"
        );
    }

    #[test]
    fn a_scrolled_conversation_offers_every_end_it_is_not_already_at() {
        let heights = [4_000];
        for (scroll, top, bottom, held) in [
            (
                TranscriptScroll::Newest,
                true,
                false,
                "at the newest message",
            ),
            (TranscriptEnd::Top.scroll(), false, true, "at the opening"),
            (
                TranscriptScroll::Held {
                    message: 0,
                    pixels: 100,
                },
                true,
                true,
                "between both ends",
            ),
        ] {
            let jumps = jumps_of(&heights, scroll);
            assert_eq!(
                jump_to(jumps, TranscriptEnd::Top).is_some(),
                top,
                "a conversation held {held} must offer the way back to its opening: {top}"
            );
            assert_eq!(
                jump_to(jumps, TranscriptEnd::Bottom).is_some(),
                bottom,
                "a conversation held {held} must offer the way to its newest message: {bottom}"
            );
        }
    }

    #[test]
    fn both_end_controls_stand_inside_the_band_clear_of_each_other_and_the_scrollbar() {
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let layout = layout_from(&[4_000]);
        let scroll = TranscriptScroll::Held {
            message: 0,
            pixels: 100,
        };
        let bar = layout.scrollbar(width, scroll);
        let grip = bar.grip_area();
        let top = jump_to(jumps_of(&[4_000], scroll), TranscriptEnd::Top).expect("offered");
        let bottom = jump_to(jumps_of(&[4_000], scroll), TranscriptEnd::Bottom).expect("offered");

        for (name, area) in [("top", top), ("bottom", bottom)] {
            assert!(
                area.y >= layout.band_top && area.y + area.height <= layout.band_bottom,
                "the {name} control must stand wholly inside the band it floats over"
            );
            assert!(
                area.x >= DEFAULT_SIDEBAR_WIDTH && area.x + area.width <= grip.x,
                "the {name} control must not be reached through the scrollbar's grip"
            );
            // An odd amount of room leaves one pixel that cannot be split.
            let (before, after) = (
                area.x - DEFAULT_SIDEBAR_WIDTH,
                grip.x - (area.x + area.width),
            );
            assert!(
                (before - after).abs() <= 1,
                "the {name} control must stand centered across the conversation, \
                 not {before} in from the left and {after} in from the right"
            );
        }
        assert!(
            top.y + top.height < bottom.y,
            "the two must leave the conversation between them readable"
        );
        assert_eq!(
            top.y - layout.band_top,
            layout.band_bottom - (bottom.y + bottom.height),
            "each must hug its own edge of the band by the same margin"
        );
    }

    #[test]
    fn a_band_too_short_to_float_both_controls_offers_neither() {
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let short = (transcript_jump_height() + TRANSCRIPT_JUMP_INSET) * 2 - 1;
        for end in TranscriptEnd::ALL {
            assert_eq!(
                transcript_jump_area(
                    DEFAULT_SIDEBAR_WIDTH,
                    width,
                    content_top(),
                    content_top() + short,
                    end
                ),
                None,
                "a control that covered the band would hide what it offers to leave"
            );
            assert!(
                transcript_jump_area(
                    DEFAULT_SIDEBAR_WIDTH,
                    width,
                    content_top(),
                    content_top() + short + 1,
                    end
                )
                .is_some(),
                "and one more pixel of band is room for both"
            );
        }
    }

    #[test]
    fn a_window_too_narrow_to_hold_a_control_clear_of_the_scrollbar_offers_none() {
        let (band_top, band_bottom) = band();
        let narrowest = DEFAULT_SIDEBAR_WIDTH
            + transcript_jump_width()
            + TRANSCRIPT_JUMP_INSET * 2
            + scrollbar_width()
            + SCROLLBAR_TRANSCRIPT_MARGIN
            + SCROLLBAR_GRIP;
        for end in TranscriptEnd::ALL {
            assert_eq!(
                transcript_jump_area(
                    DEFAULT_SIDEBAR_WIDTH,
                    narrowest - 1,
                    band_top,
                    band_bottom,
                    end
                ),
                None
            );
            assert!(transcript_jump_area(
                DEFAULT_SIDEBAR_WIDTH,
                narrowest,
                band_top,
                band_bottom,
                end
            )
            .is_some());
        }
    }

    pub(crate) fn searchable_chat() -> Chat {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        for index in 0..80 {
            chat.messages.push(ChatMessage {
                speaker: Speaker::Agent,
                text: format!("answer number {index}"),
                item_id: None,
                model: None,
                at_unix_ms: None,
            });
        }
        chat.messages[3].text = "the menu bar is running".to_owned();
        chat
    }

    pub(crate) fn searchable_layout(font: &Font, chat: &Chat) -> Arc<TranscriptLayout> {
        layout_transcript(
            font,
            chat,
            DEFAULT_SIDEBAR_WIDTH,
            980,
            720,
            transcript_top(content_top(), true),
            false,
            None,
            1,
            1.0,
        )
    }

    /// Baseline `ChatAttentionState` for a started, idle chat: the plain case the attention
    /// indicator represents.
    pub(crate) const WAITING_CHAT: ChatAttentionState = ChatAttentionState {
        group: None,
        archived: false,
        deleting: false,
        pending_confirmation: false,
        pending_question: false,
        handed_off: false,
        started: true,
        working: false,
        dispatching: false,
        answering: false,
        excused: false,
        merge: None,
        merging_automatically: false,
        repairing_unattended: false,
        coordinated: false,
        chat: None,
        started_by: None,
        settling: false,
    };

    pub(crate) fn jumps_of(
        heights: &[i32],
        scroll: TranscriptScroll,
    ) -> [(TranscriptEnd, Option<Area>); TranscriptEnd::ALL.len()] {
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        transcript_jump_layout(
            DEFAULT_SIDEBAR_WIDTH,
            width,
            layout_from(heights).scrollbar(width, scroll),
        )
    }

    pub(crate) fn jump_to(
        jumps: [(TranscriptEnd, Option<Area>); TranscriptEnd::ALL.len()],
        end: TranscriptEnd,
    ) -> Option<Area> {
        jumps
            .into_iter()
            .find(|(candidate, _)| *candidate == end)
            .and_then(|(_, area)| area)
    }

    pub(crate) fn drawn_transcript_jump(
        end: TranscriptEnd,
        hovered: bool,
        under: Color,
    ) -> Vec<Vec<(u8, u8, u8)>> {
        let font = test_font();
        let margin = 4;
        let width = transcript_jump_width() + margin * 2;
        let height = transcript_jump_height() + margin * 2;
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
        fill(&mut canvas, under);
        draw_transcript_jump(
            &mut canvas,
            &font,
            Area {
                x: margin,
                y: margin,
                width: transcript_jump_width(),
                height: transcript_jump_height(),
            },
            end,
            hovered,
        );
        (0..transcript_jump_height())
            .map(|row| {
                (0..transcript_jump_width())
                    .map(|column| {
                        let index = (((row + margin) * width + column + margin) * 4) as usize;
                        (pixels[index + 2], pixels[index + 1], pixels[index])
                    })
                    .collect()
            })
            .collect()
    }

    /// How far apart two colors are, as the widest a single channel differs.
    /// Anything under [`VISIBLY_APART`] reads as the same color on screen.
    pub(crate) fn channels_apart(pixel: (u8, u8, u8), color: Color) -> i32 {
        let apart = |drawn: u8, against: u8| (i32::from(drawn) - i32::from(against)).abs();
        apart(pixel.0, color.0)
            .max(apart(pixel.1, color.1))
            .max(apart(pixel.2, color.2))
    }

    pub(crate) const VISIBLY_APART: i32 = 12;
}

#[cfg(test)]
mod startup_tests;

#[cfg(test)]
mod tests {
    use crate::tests_prelude::*;

    #[test]
    fn hidden_frontend_comm_is_exact_and_kernel_sized() {
        assert_eq!(MUTATOR_FRONTEND_COMM, b"mutator-ui");
        assert!(!MUTATOR_FRONTEND_COMM.contains(&0));
        assert!(MUTATOR_FRONTEND_COMM.len() < 16);
    }

    #[test]
    fn an_archived_chat_is_offered_no_vm_control_at_all() {
        assert!(vm_control_is_offered_for(true, false));
        assert!(
            !vm_control_is_offered_for(true, true),
            "an archived chat must not be offered something its host is bound to refuse"
        );
        assert!(!vm_control_is_offered_for(false, false));
    }

    #[test]
    fn a_settings_offset_past_the_last_page_still_names_the_row_it_draws() {
        let layout = settings_layout(DEFAULT_SIDEBAR_WIDTH, 980, 480, 192, 20, usize::MAX);
        assert_eq!(
            layout.scrollbar.offset,
            layout.scrollbar.total - layout.scrollbar.visible
        );
        let first = layout.first_visible(usize::MAX, 20);
        let last = layout.drawn_rows(usize::MAX, 20) - 1;
        let remove = layout.remove_area(last);
        assert_eq!(
            layout.remove_at(
                (f64::from(remove.x + 2), f64::from(remove.y + 2)),
                usize::MAX,
                20
            ),
            Some(first + last)
        );
        assert_eq!(first + last, 19);
    }

    fn leftmost(rows: &[Vec<u8>], row: usize) -> Option<usize> {
        rows[row].iter().position(|ink| *ink > 0)
    }

    #[test]
    fn italic_leans_forward_and_still_stands_on_its_baseline() {
        let rows = drawn_run(
            "H",
            Emphasis {
                italic: true,
                ..Emphasis::default()
            },
        );
        let inked: Vec<usize> = (0..rows.len())
            .filter(|row| leftmost(&rows, *row).is_some())
            .collect();
        let (top, bottom) = (inked[0], *inked.last().expect("the glyph leaves ink"));
        assert!(
            leftmost(&rows, top) > leftmost(&rows, bottom),
            "the top of the glyph stands to the right of its foot"
        );
        let upright = drawn_run("H", Emphasis::default());
        assert_eq!(
            leftmost(&rows, bottom),
            leftmost(&upright, bottom),
            "and the foot itself has not moved: the glyph pivots on its baseline"
        );
    }
}

#[cfg(test)]
mod performance;

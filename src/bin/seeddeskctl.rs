use std::env;

use seeddesk::{
    build_id,
    desktop_protocol::CONTROLLER_BUNDLE_REJECTION_EXIT_CODE,
    generation_bundle::{generation_bundle_contract_version, GENERATION_BUNDLE_VERSION_ARGUMENT},
};

#[path = "seeddeskctl/artifacts.rs"]
mod artifacts;
#[path = "seeddeskctl/background.rs"]
mod background;
#[path = "seeddeskctl/cli.rs"]
mod cli;
#[path = "seeddeskctl/contract.rs"]
mod contract;
#[path = "seeddeskctl/device_groups.rs"]
mod device_groups;
#[path = "seeddeskctl/diagnostics.rs"]
mod diagnostics;
#[path = "seeddeskctl/footprint.rs"]
mod footprint;
#[path = "seeddeskctl/generation.rs"]
mod generation;
#[path = "seeddeskctl/launch.rs"]
mod launch;
#[path = "seeddeskctl/locking.rs"]
mod locking;
#[path = "seeddeskctl/maintenance.rs"]
mod maintenance;
#[path = "seeddeskctl/preflight.rs"]
mod preflight;
#[path = "seeddeskctl/process.rs"]
mod process;
#[path = "seeddeskctl/restart.rs"]
mod restart;
#[path = "seeddeskctl/saved_build_commands.rs"]
mod saved_build_commands;
#[path = "seeddeskctl/session.rs"]
mod session;
#[cfg(test)]
#[path = "seeddeskctl/tests.rs"]
mod tests;
#[path = "seeddeskctl/trust.rs"]
mod trust;
#[path = "seeddeskctl/uninstall.rs"]
mod uninstall;
#[path = "seeddeskctl/user_namespaces.rs"]
mod user_namespaces;

fn main() {
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    if let Some(request) = seeddesk::restart_handoff::HandoffRequest::parse(&arguments) {
        std::process::exit(restart::accept_restart_handoff(request));
    }

    if env::args().nth(1).as_deref() == Some("--maintenance-account-uninstall-v1") {
        if let Err(error) = maintenance::account_bridge() {
            eprintln!("Account uninstall refused: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(
            saved_build_commands::CONTROLLER_V1_FLAG,
        ))
    {
        if let Err(error) = saved_build_commands::execute_controller_v1(&arguments) {
            eprintln!("Saved build controller failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "fault-injection")]
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--account-launch-mode-fixture"))
    {
        let result = (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                env::args_os().count() == 3 && unsafe { libc::geteuid() } == 0,
                "the protected mode fixture needs root and exactly one mode"
            );
            match env::args().nth(2).as_deref() {
                Some("account-v1") => seeddesk::locations::broker_mode::publish_account_fixture(),
                _ => anyhow::bail!("unknown fixture launch mode"),
            }
        })();
        if let Err(error) = result {
            eprintln!("Protected mode fixture failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "fault-injection")]
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--withdraw-account-layout-fixture"))
    {
        let result = (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                env::args_os().count() == 2 && unsafe { libc::geteuid() } != 0,
                "fixed account withdrawal fixture accepts no payload"
            );
            seeddesk::locations::RuntimeLocations::for_uid(unsafe { libc::geteuid() })?
                .withdraw_activation()
        })();
        if let Err(error) = result {
            eprintln!("Account withdrawal fixture failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "fault-injection")]
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--account-supervision-fixture"))
    {
        let result = (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                env::args_os().count() == 3,
                "fixed fixture needs exactly one operation"
            );
            session::account::fixture(&env::args().nth(2).unwrap())
        })();
        if let Err(error) = result {
            eprintln!("account fixture failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }

    #[cfg(feature = "fault-injection")]
    if env::args_os()
        .collect::<Vec<_>>()
        .get(1)
        .is_some_and(|arg| arg == "--activate-account-layout-fixture")
    {
        let result = (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                env::args_os().count() == 2 && unsafe { libc::geteuid() } != 0,
                "account activation fixture takes no payload and runs only as the account"
            );
            let layout =
                seeddesk::locations::RuntimeLocations::for_uid(unsafe { libc::geteuid() })?;
            seeddesk::runtime_installation::seed_fixture_installation_nonce(&layout)?;
            layout.publish_activation()
        })();
        if let Err(error) = result {
            eprintln!("Account layout fixture failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if arguments
        .first()
        .is_some_and(|arg| arg == seeddesk::authentication::CHECK_ARGUMENT)
    {
        std::process::exit(seeddesk::authentication::check_main(&arguments));
    }
    if session::login::running_as_session_program() {
        if let Err(error) = session::login::hold_login() {
            eprintln!("SeedDesk session program failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--seeddesk-build-id")])
    {
        println!("{}", build_id());
        return;
    }
    if env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from(session::account::HANDOFF_ARGUMENT)])
    {
        println!("{}", session::account::HANDOFF_VERSIONS);
        return;
    }
    if env::args_os().skip(1).eq([std::ffi::OsString::from(
        session::account::LOGIN_CONTRACTS_ARGUMENT,
    )]) {
        for version in seeddesk::spawner::SPOKEN_LOGIN_CONTRACTS {
            println!("{version}");
        }
        return;
    }
    if env::args_os().skip(1).eq([std::ffi::OsString::from(
        "--seeddesk-controller-api-version",
    )]) {
        println!("{}", contract::current_controller_compatibility_version());
        return;
    }
    if env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--seeddesk-desktop-contract-key")])
    {
        println!("{}", seeddesk_desktop_contract::current());
        return;
    }
    // How this controller names a generation. The Mutator predicts the name
    // of the bundle it is about to have frozen, so it asks first rather than
    // publishing through a controller that would answer differently.
    if env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from(GENERATION_BUNDLE_VERSION_ARGUMENT)])
    {
        println!("{}", generation_bundle_contract_version());
        return;
    }
    if let Err(error) = cli::execute() {
        eprintln!("SeedDesk controller failed: {error:#}");
        let code = if error
            .downcast_ref::<generation::bundle::BundleRejection>()
            .is_some()
        {
            CONTROLLER_BUNDLE_REJECTION_EXIT_CODE
        } else {
            1
        };
        std::process::exit(code);
    }
}

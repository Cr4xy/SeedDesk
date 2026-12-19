//! Fixed root maintenance. No broker or account-controller library is linked.

use anyhow::{ensure, Result};
use clap::{Parser, Subcommand};

use seeddesk_root_controller::{
    clock, host_provider_replacements, launch_mode, locations, operation_lock, process,
    seeddesk_location,
};

#[path = "support/device_groups.rs"]
mod device_groups;
#[path = "support/digest.rs"]
mod digest;
mod footprint;
#[path = "support/identity.rs"]
mod identity;
use seeddesk_root_lock_diagnostics as lock_diagnostics;
mod maintenance;
#[path = "support/native_packages.rs"]
mod native_packages;
mod session;
#[path = "support/system_executables.rs"]
mod system_executables;
mod trust;
mod uninstall;

const SYSTEMCTL_PATH: &str = "/usr/bin/systemctl";
const LOGINCTL_PATH: &str = "/usr/bin/loginctl";

fn owner_is_immutable_root(uid: u32) -> bool {
    uid == 0
}

#[derive(Parser)]
#[command(
    name = "seeddeskctl",
    about = "SeedDesk's fixed account-mode root maintenance"
)]
struct Arguments {
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    Stop,
    Cleanup,
    Uninstall(uninstall::Options),
    CrashReport,
}
impl Operation {
    fn name(&self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Cleanup => "cleanup",
            Self::Uninstall(_) => "uninstall",
            Self::CrashReport => "crash-report",
        }
    }
}

fn execute() -> Result<i32> {
    let words: Vec<_> = std::env::args().skip(1).collect();
    if words == ["--seeddesk-root-controller-kind"] {
        println!("{}", seeddesk_root_controller::KIND);
        return Ok(0);
    }
    trust::require_trusted_operational_controller("maintenance")?;
    ensure!(
        rustix::process::geteuid().is_root(),
        "Use sudo /var/lib/seeddesk/maintenance/seeddeskctl for root maintenance."
    );
    if words.first().map(String::as_str) == Some("--seeddesk-apt-removal-guard") {
        ensure!(
            words.len() == 2,
            "The package removal guard needs one package name."
        );
        uninstall::apt_removal_guard(&words[1])?;
        return Ok(0);
    }
    if words.first().map(String::as_str) == Some("--seeddesk-apt-dependency-guard") {
        ensure!(
            words.len() == 2,
            "The dependency removal guard needs one package name."
        );
        uninstall::apt_dependency_guard(&words[1])?;
        return Ok(0);
    }
    let arguments = Arguments::parse();
    ensure!(
        seeddesk_root_controller::operation_allowed(
            rustix::process::geteuid().as_raw(),
            arguments.operation.name()
        ),
        "This operation needs explicit root maintenance."
    );
    match arguments.operation {
        Operation::Stop => seeddesk_root_controller::operations::stop_or_cleanup(
            maintenance::lock_owners(crate::owner_is_immutable_root)?,
            false,
            maintenance::stop,
            maintenance::recover,
        )?,
        Operation::Cleanup => seeddesk_root_controller::operations::stop_or_cleanup(
            maintenance::lock_owners(crate::owner_is_immutable_root)?,
            true,
            maintenance::stop,
            maintenance::recover,
        )?,
        Operation::Uninstall(options) => return Ok(uninstall::run(options)),
        Operation::CrashReport => println!(
            "{}",
            seeddesk_root_controller::crash_report::write()?.display()
        ),
    }
    Ok(0)
}

fn main() {
    let code = match execute() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("SeedDesk maintenance could not finish: {error:#}");
            1
        }
    };
    std::process::exit(code);
}

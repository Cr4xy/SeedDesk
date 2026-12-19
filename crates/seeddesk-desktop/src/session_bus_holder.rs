//! Same-image service dispatch; bus and native storage custody live in libraries.
use seeddesk_private_bus::HelperStage;
use seeddesk_shell_capture::picture_saver;
use seeddesk_storage_services::{gvfs, network_locations, removable_devices, sshfs_helper};
#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-desktop/fault-injection");

use std::{
    env,
    ffi::{OsStr, OsString},
    path::Path,
};

fn main() {
    seeddesk_private_bus::run(dispatch);
}

fn dispatch(stage: HelperStage, arguments: &[OsString]) -> bool {
    match stage {
        HelperStage::Early => {
            if let Some(result) = gvfs::internal_mode() {
                if result.is_err() {
                    eprintln!("The phone and camera connection helper stopped.");
                    std::process::exit(1);
                }
                return true;
            }
            if env::args_os().nth(1).as_deref()
                == Some(OsStr::new(seeddesk_core::gvfs_protocol::SERVICE_ARGUMENT))
            {
                if gvfs::run().is_err() {
                    eprintln!("Phone and camera browsing could not start.");
                    std::process::exit(1);
                }
                return true;
            }
            if env::args_os().nth(1).as_deref() == Some(OsStr::new(sshfs_helper::PROBE_ARGUMENT)) {
                let ready = env::args_os()
                    .nth(2)
                    .is_some_and(|path| sshfs_helper::directory_ready(Path::new(&path)));
                std::process::exit(if ready { 0 } else { 1 });
            }
            if env::args_os().nth(1).as_deref() == Some(OsStr::new(sshfs_helper::ARGUMENT)) {
                match sshfs_helper::run() {
                    Ok(code) => std::process::exit(code),
                    Err(error) => {
                        eprintln!("SSHFS helper failed: {error:#}");
                        std::process::exit(1);
                    }
                }
            }
            if env::var_os("SEEDDESK_SSH_ASKPASS_MODE").is_some() {
                std::process::exit(if network_locations::askpass().is_ok() {
                    0
                } else {
                    1
                });
            }
        }
        HelperStage::AfterTerminal => {
            if matches!(arguments, [argument] if argument == seeddesk_core::network_locations_protocol::SERVICE_ARGUMENT)
            {
                if network_locations::run().is_err() {
                    eprintln!("Network locations could not start. Check the saved location configuration and SSHFS runtime.");
                    std::process::exit(1);
                }
                return true;
            }
            if matches!(arguments, [argument] if argument == seeddesk_core::removable_devices_protocol::SERVICE_ARGUMENT)
            {
                if let Err(error) = removable_devices::run() {
                    eprintln!("Removable devices could not start: {error:#}");
                    std::process::exit(1);
                }
                return true;
            }
            if arguments
                .first()
                .is_some_and(|argument| argument == picture_saver::ARGUMENT)
            {
                if let Err(error) = picture_saver::run(&arguments[1..]) {
                    eprintln!("The picture could not be saved: {error:#}");
                    std::process::exit(1);
                }
                return true;
            }
        }
    }
    false
}

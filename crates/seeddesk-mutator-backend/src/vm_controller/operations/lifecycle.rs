//! SeedDesk-session and whole-guest restart operations.

use std::time::Duration;

use anyhow::{bail, ensure, Result};
use serde::Serialize;
use serde_json::{json, Value};

use super::super::guest::Guest;
use super::super::guest::GUEST_COMMAND_TIMEOUT;
use super::super::input::InputCancellation;
use super::super::process::bounded;
use super::super::process::shell_quote;
use super::super::process::without_host_paths;
use super::super::run_record::parse_process_start_ticks;
use super::super::worker::desktop_activation_count;
use super::super::worker::restore_guest_login_session;
use super::super::worker::wait_for_guest_desktop;
use super::super::worker::wait_for_guest_login_session;
use super::super::worker::wait_for_seeddesk_login_session;
use super::super::worker::BOOT_TIMEOUT;
use super::super::worker::SETUP_TIMEOUT;
use super::super::worker::{ensure_deadline, GUEST_READINESS};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply, VmProfile};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(in super::super) struct SeedDeskProcessIdentity {
    pub(in super::super) pid: u32,
    pub(in super::super) start_ticks: u64,
}

pub(in super::super) fn seeddesk_process_identity(
    guest: &Guest,
) -> Option<SeedDeskProcessIdentity> {
    let output = guest
        .ssh(
            "sudo /opt/seeddesk/account-session show --property=MainPID,StartTicks --value",
            GUEST_COMMAND_TIMEOUT,
        )
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let (reported_pid, reported_ticks) = stdout.trim().split_once('\n')?;
    let pid = reported_pid.parse::<u32>().ok().filter(|pid| *pid > 1)?;
    let start_ticks = reported_ticks
        .parse::<u64>()
        .ok()
        .filter(|ticks| *ticks > 0)?;
    Some(SeedDeskProcessIdentity { pid, start_ticks })
}

pub(in super::super) fn seeddesk_main_pid(guest: &Guest) -> Option<u32> {
    seeddesk_process_identity(guest).map(|identity| identity.pid)
}

pub(in super::super) fn guest_boot_id(guest: &Guest, action: &str) -> Result<String> {
    let boot_id = guest
        .checked_ssh(
            "cat /proc/sys/kernel/random/boot_id",
            GUEST_COMMAND_TIMEOUT,
            action,
        )?
        .trim()
        .to_owned();
    ensure!(
        !boot_id.is_empty(),
        "the guest reported no kernel boot identity"
    );
    Ok(boot_id)
}

/// Prove the exact old broker is gone before starting a replacement. A PID is
/// not an identity: systemd may reuse it while the call is still running.
pub(in super::super) fn wait_for_seeddesk_process_end(
    guest: &Guest,
    old_identity: SeedDeskProcessIdentity,
) -> Result<()> {
    let command = format!("cat /proc/{}/stat", old_identity.pid);
    let deadline = GUEST_READINESS.deadline(Duration::from_secs(60));
    loop {
        if let Ok(output) = guest.ssh(&command, GUEST_COMMAND_TIMEOUT) {
            if !output.status.success()
                || String::from_utf8(output.stdout)
                    .ok()
                    .and_then(|stat| parse_process_start_ticks(&stat))
                    != Some(old_identity.start_ticks)
            {
                return Ok(());
            }
        }
        ensure_deadline(
            deadline,
            "the old SeedDesk broker process did not end after the trusted controller stopped it",
        )?;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the old broker ending inside the guest is seen only by asking the guest
        // over SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(250)));
    }
}

pub(in super::super) fn start_seeddesk_and_record_health(
    guest: &mut Guest,
    activation_before: u64,
) -> Result<()> {
    wait_for_guest_login_session(guest)?;
    guest.checked_ssh(
        &guest.launch_command,
        SETUP_TIMEOUT,
        "start SeedDesk in the guest",
    )?;
    wait_for_seeddesk_login_session(guest)?;
    if guest.profile != VmProfile::Vkms {
        wait_for_guest_desktop(guest, activation_before)?;
    }
    ensure!(
        seeddesk_main_pid(guest).is_some(),
        "SeedDesk reported no running broker process after startup"
    );
    if guest.profile != VmProfile::Vkms {
        guest.refresh_pointer_topology()?;
        if let Some(pointer) = guest.pointer {
            guest.place_pointer(pointer)?;
        }
    }
    guest.desktop_ready = true;
    guest.desktop_failure = None;
    Ok(())
}

fn restart_seeddesk_command(log_filter: Option<&str>) -> Result<String> {
    let mut inner = String::from(
        r#"controller=/home/seedtest/.local/share/seeddesk/runtime/artifact/seeddeskctl; "$controller" restart-account-broker --expected-build-id "$("$controller" --seeddesk-build-id)""#,
    );
    if let Some(filter) = log_filter {
        seeddesk_core::session_supervisor::validate_log_filter(filter)?;
        inner.push_str(" --log-filter ");
        inner.push_str(&shell_quote(filter));
    }
    inner.push_str(" && /usr/bin/python3 /opt/seeddesk/account-session capture");
    Ok(format!(
        "sudo /usr/bin/python3 /opt/seeddesk/account-session launch {}",
        shell_quote(&inner)
    ))
}

pub(in super::super) fn restart_seeddesk(
    guest: &mut Guest,
    log_filter: Option<&str>,
) -> Result<VmPortalReply> {
    if let Some(filter) = log_filter {
        seeddesk_core::session_supervisor::validate_log_filter(filter)?;
    }
    let Some(old_identity) = seeddesk_process_identity(guest) else {
        let failure = "SeedDesk has no running broker process to restart.".to_owned();
        guest.desktop_ready = false;
        guest.desktop_failure = Some(failure.clone());
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Failed,
            "SeedDesk has no running broker process to restart; the guest remains reachable.",
            json!({
                "old_pid": Value::Null,
                "new_pid": Value::Null,
                "old_process": Value::Null,
                "new_process": Value::Null,
                "desktop": "failed",
                "failure": failure,
                "revision_oid": guest.revision_oid,
            }),
        ));
    };
    let old_pid = old_identity.pid;
    let boot_id = guest_boot_id(
        guest,
        "read the guest's kernel boot identity before restarting SeedDesk",
    )?;
    let activation_before = desktop_activation_count(guest)?;
    // Release held inputs before replacing compositor so controller and new session state cannot
    // diverge.
    guest.release_all_input()?;
    let restart_command = restart_seeddesk_command(log_filter)?;
    let stop = match guest.ssh(&restart_command, SETUP_TIMEOUT) {
        Ok(stop) => stop,
        Err(error) => {
            let failure = bounded(
                &without_host_paths(&format!(
                    "the account restart command could not be completed: {error:#}"
                )),
                1024,
            );
            guest.desktop_ready = false;
            guest.desktop_failure = Some(failure.clone());
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Failed,
                "The account restart command could not be completed; the guest remains reachable.",
                json!({
                    "old_pid": old_pid,
                    "new_pid": seeddesk_main_pid(guest),
                    "old_process": old_identity,
                    "new_process": seeddesk_process_identity(guest),
                    "desktop": "failed",
                    "failure": failure,
                    "stop_status": Value::Null,
                    "boot_id": boot_id,
                    "revision_oid": guest.revision_oid,
                }),
            ));
        }
    };
    if !stop.status.success() {
        let stderr = bounded(
            &without_host_paths(String::from_utf8_lossy(&stop.stderr).trim()),
            512,
        );
        let status_label = stop
            .status
            .code()
            .map_or_else(|| "signal".to_owned(), |code| code.to_string());
        let failure = if stderr.is_empty() {
            format!(
                "The account controller returned status {status_label} while requesting Restart."
            )
        } else {
            format!(
                "The account controller returned status {status_label} while requesting Restart: {stderr}"
            )
        };
        guest.desktop_ready = false;
        guest.desktop_failure = Some(failure.clone());
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Failed,
            "The account controller refused Restart; the guest remains reachable.",
            json!({
                "old_pid": old_pid,
                "new_pid": seeddesk_main_pid(guest),
                "old_process": old_identity,
                "new_process": seeddesk_process_identity(guest),
                "desktop": "failed",
                "failure": failure,
                "stop_status": stop.status.code(),
                "boot_id": boot_id,
                "revision_oid": guest.revision_oid,
            }),
        ));
    }
    guest.desktop_ready = false;
    guest.desktop_failure = Some("SeedDesk did not complete its requested restart.".to_owned());
    let result = wait_for_seeddesk_process_end(guest, old_identity)
        .and_then(|()| {
            wait_for_seeddesk_login_session(guest)?;
            if guest.profile != VmProfile::Vkms {
                wait_for_guest_desktop(guest, activation_before)?;
                guest.refresh_pointer_topology()?;
                if let Some(pointer) = guest.pointer {
                    guest.place_pointer(pointer)?;
                }
            }
            guest.desktop_ready = true;
            guest.desktop_failure = None;
            Ok(())
        })
        .and_then(|()| {
            let boot_after = guest_boot_id(
                guest,
                "read the guest's kernel boot identity after restarting SeedDesk",
            )?;
            ensure!(
                boot_after == boot_id,
                "the guest operating system changed while only SeedDesk was meant to restart"
            );
            Ok(())
        });
    let new_identity = seeddesk_process_identity(guest);
    let new_pid = new_identity.map(|identity| identity.pid);
    if let Err(error) = result {
        let failure = bounded(&without_host_paths(&format!("{error:#}")), 1024);
        guest.desktop_ready = false;
        guest.desktop_failure = Some(failure.clone());
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Failed,
            "SeedDesk did not become ready after its restart; the guest remains reachable.",
            json!({
                "old_pid": old_pid,
                "new_pid": new_pid,
                "old_process": old_identity,
                "new_process": new_identity,
                "desktop": "failed",
                "failure": failure,
                "stop_status": stop.status.code(),
                "boot_id": boot_id,
                "revision_oid": guest.revision_oid,
            }),
        ));
    }
    if new_identity.is_none() || new_identity == Some(old_identity) {
        let failure = "SeedDesk reported ready without replacing its broker process.".to_owned();
        guest.desktop_ready = false;
        guest.desktop_failure = Some(failure.clone());
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Failed,
            "SeedDesk did not establish a fresh broker process; the guest remains reachable.",
            json!({
                "old_pid": old_pid,
                "new_pid": new_pid,
                "old_process": old_identity,
                "new_process": new_identity,
                "desktop": "failed",
                "failure": failure,
                "stop_status": stop.status.code(),
                "boot_id": boot_id,
                "revision_oid": guest.revision_oid,
            }),
        ));
    }
    let effective_log_filter =
        log_filter.unwrap_or(seeddesk_core::session_supervisor::DEFAULT_BROKER_LOG_FILTER);
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        "SeedDesk restarted inside the existing guest and became ready.",
        json!({
            "old_pid": old_pid,
            "new_pid": new_pid,
            "old_process": old_identity,
            "new_process": new_identity,
            "desktop": "ready",
            "log_filter": effective_log_filter,
            "stop_status": stop.status.code(),
            "boot_id": boot_id,
            "revision_oid": guest.revision_oid,
        }),
    ))
}

pub(in super::super) fn restart_guest(guest: &mut Guest) -> Result<VmPortalReply> {
    let old_identity = seeddesk_process_identity(guest);
    let old_pid = old_identity.map(|identity| identity.pid);
    let old_boot_id = guest_boot_id(
        guest,
        "read the guest's kernel boot identity before restart",
    )?;
    guest.release_all_input()?;
    guest.stop_input_observer();
    guest.desktop_ready = false;
    guest.desktop_failure = Some("The guest did not complete its requested restart.".to_owned());
    let _ = guest.ssh("sudo systemctl reboot", Duration::from_secs(15));
    let up_deadline = GUEST_READINESS.deadline(BOOT_TIMEOUT);
    let new_boot_id = loop {
        if let Some(status) = crate::try_wait_observed_child(&mut guest.process)? {
            bail!("the guest emulator ended during restart: {status}");
        }
        if let Ok(output) = guest.ssh(
            "cat /proc/sys/kernel/random/boot_id",
            Duration::from_secs(5),
        ) {
            let new_boot_id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if output.status.success() && !new_boot_id.is_empty() && new_boot_id != old_boot_id {
                break new_boot_id;
            }
        }
        ensure_deadline(
            up_deadline,
            "the guest never returned over SSH with a new kernel boot identity",
        )?;
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt a rebooting guest announces nothing until it answers SSH again
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_secs(2)));
    };
    // This is a new boot. Take its own baseline after SSH returns: journals
    // may be persistent or volatile, and neither should let an old boot's
    // activation satisfy this restart.
    let result = guest
        .ensure_input_observer(InputCancellation::None)
        .and_then(|()| restore_guest_login_session(guest))
        .and_then(|()| {
            let activation_before = desktop_activation_count(guest)?;
            start_seeddesk_and_record_health(guest, activation_before)
        });
    let new_identity = seeddesk_process_identity(guest);
    let new_pid = new_identity.map(|identity| identity.pid);
    if let Err(error) = result {
        let failure = bounded(&without_host_paths(&format!("{error:#}")), 1024);
        guest.desktop_ready = false;
        guest.desktop_failure = Some(failure.clone());
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Failed,
            "The guest restarted, but SeedDesk did not become ready; diagnostics remain available.",
            json!({
                "old_pid": old_pid,
                "new_pid": new_pid,
                "old_process": old_identity,
                "new_process": new_identity,
                "old_boot_id": old_boot_id,
                "new_boot_id": new_boot_id,
                "overlay": "preserved",
                "desktop": "failed",
                "failure": failure,
                "revision_oid": guest.revision_oid,
            }),
        ));
    }
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        "The guest operating system restarted on the same private overlay, and SeedDesk became ready.",
        json!({
            "old_pid": old_pid,
            "new_pid": new_pid,
            "old_process": old_identity,
            "new_process": new_identity,
            "old_boot_id": old_boot_id,
            "new_boot_id": new_boot_id,
            "overlay": "preserved",
            "desktop": "ready",
            "revision_oid": guest.revision_oid,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::restart_seeddesk_command;

    #[test]
    fn restart_seeddesk_command_preserves_plain_command_and_quotes_valid_log_filter() {
        assert_eq!(
            restart_seeddesk_command(None).unwrap(),
            r#"sudo /usr/bin/python3 /opt/seeddesk/account-session launch 'controller=/home/seedtest/.local/share/seeddesk/runtime/artifact/seeddeskctl; "$controller" restart-account-broker --expected-build-id "$("$controller" --seeddesk-build-id)" && /usr/bin/python3 /opt/seeddesk/account-session capture'"#
        );

        let with_filter =
            restart_seeddesk_command(Some("seeddesk::compositor=debug,seeddesk=info,warn"))
                .unwrap();
        assert!(
            with_filter
                .contains("--log-filter '\\''seeddesk::compositor=debug,seeddesk=info,warn'\\''"),
            "{with_filter}"
        );
        assert!(with_filter.ends_with("capture'"), "{with_filter}");

        assert!(restart_seeddesk_command(Some("")).is_err());
        assert!(restart_seeddesk_command(Some("seeddesk=debug;id")).is_err());
    }
}

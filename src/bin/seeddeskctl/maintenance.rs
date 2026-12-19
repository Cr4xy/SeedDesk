//! Account-side maintenance bridge. Root maintenance delegates here only after
//! a complete credential drop, so home traversal never runs with root authority.
use anyhow::{ensure, Context, Result};
use std::os::unix::process::CommandExt;
use std::process::Command;

fn close_descriptors() -> std::io::Result<()> {
    if unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn account_bridge() -> Result<()> {
    let uid = crate::uninstall::account::account_credentials()?;
    let dry_run = std::env::args_os().skip(2).any(|arg| arg == "--dry-run");
    let Some(controller) = bridge_controller(
        dry_run,
        || {
            crate::uninstall::advisory::print(&mut std::io::stdout().lock());
        },
        || {
            let identity = seeddesk::authentication::identity::by_uid(uid)?;
            seeddesk::locations::RuntimeLocations::for_account(uid, &identity.home)
        },
    )?
    else {
        return Ok(());
    };
    let mut command = Command::new(controller);
    command
        .arg("uninstall-account")
        .args(std::env::args_os().skip(2))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/");
    unsafe {
        command.pre_exec(close_descriptors);
    }
    Err(command.exec())
        .context("execute the current account uninstaller after dropping all root credentials")
}

fn bridge_controller(
    dry_run: bool,
    observe: impl FnOnce(),
    layout: impl FnOnce() -> Result<seeddesk::locations::RuntimeLocations>,
) -> Result<Option<std::path::PathBuf>> {
    if dry_run {
        observe();
    }
    let layout = layout()?;
    let controller = layout.resolve(seeddesk::locations::TRUSTED_CONTROLLER_PATH);
    if !controller.try_exists()? {
        ensure!(
            !layout
                .resolve(seeddesk::locations::ARTIFACT_DIRECTORY)
                .exists(),
            "account controller is missing from an existing runtime; repair before uninstall"
        );
        return Ok(None);
    }
    seeddesk::runtime_trust::verify_entry(
        &layout,
        &controller,
        seeddesk::runtime_trust::RuntimeEntry::Executable,
    )?;
    Ok(Some(controller))
}

#[cfg(test)]
mod tests {
    #[test]
    fn bridge_observations_precede_missing_runtime_and_run_only_in_dry_run() {
        let home = tempfile::tempdir().unwrap();
        for dry_run in [false, true] {
            let mut observed = false;
            assert!(super::bridge_controller(
                dry_run,
                || {
                    observed = true;
                },
                || seeddesk::locations::RuntimeLocations::for_account(
                    unsafe { libc::geteuid() },
                    home.path()
                )
            )
            .unwrap()
            .is_none());
            assert_eq!(observed, dry_run);
        }
        let mut observed = false;
        assert!(super::bridge_controller(
            true,
            || observed = true,
            || anyhow::bail!("unusable home")
        )
        .is_err());
        assert!(observed);
    }

    #[test]
    fn root_controller_choices_never_include_the_account_or_rollback_parent() {
        assert_eq!(
            crate::trust::root_controller_paths(),
            ["/var/lib/seeddesk/maintenance/seeddeskctl"]
        );
        assert!(
            !std::path::Path::new(seeddesk::locations::MAINTENANCE_CONTROLLER_PATH)
                .starts_with(seeddesk::locations::ARTIFACT_DIRECTORY)
        );
    }
}

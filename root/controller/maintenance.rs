use anyhow::{ensure, Context, Result};
use std::{
    fs,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

const SPAWNER: &str = "/usr/lib/seeddesk/spawner/seeddesk-spawner";
const ACCOUNT_BRIDGE: &str = "/var/lib/seeddesk/maintenance/seeddeskctl-account";

pub(crate) fn account_mode() -> Result<bool> {
    Ok(crate::launch_mode::read()? == crate::launch_mode::LaunchMode::Account)
}

fn fixed(argument: &str, purpose: &str) -> Result<()> {
    crate::trust::verify_stable_system_executable(Path::new(SPAWNER), "installed spawner")?;
    let mut command = Command::new(SPAWNER);
    command
        .arg(argument)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::null());
    unsafe {
        command.pre_exec(crate::process::close_descriptors);
    }
    ensure!(
        command.status()?.success(),
        "SeedDesk's fixed root helper could not {purpose}. Recovery evidence was retained."
    );
    Ok(())
}

pub(crate) fn stop() -> Result<()> {
    let result = fixed("--maintenance-stop", "end its login");
    // The fixed opener owns its return session. Close only SeedDesk-named
    // console units, also covering an opener that died before adoption.
    let units = crate::process::command_output(
        Command::new(crate::SYSTEMCTL_PATH).args([
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "seeddesk-login.service",
            "seeddesk-login@*.service",
        ]),
        "Find SeedDesk's console logins",
    )?;
    // The existing controller's budget: two 10-second service stops, the
    // three-second background stop, and ten seconds for systemd bookkeeping.
    let watchdog = crate::clock::Watchdog::named("stop SeedDesk console logins");
    let service_stop = std::time::Duration::from_secs(10);
    let background_stop = std::time::Duration::from_secs(3);
    let now = watchdog.now();
    let deadline = now + service_stop * 2 + background_stop + service_stop;
    // Reserve the bookkeeping portion for the opener's own exit. Forcing its
    // unit immediately after holder cleanup races its return-session activation.
    let natural_exit_deadline = now + service_stop;
    for line in units.lines() {
        let name = line
            .split_whitespace()
            .next()
            .context("The host returned an empty console unit")?;
        ensure!(
            name == "seeddesk-login.service"
                || name
                    .strip_prefix("seeddesk-login@")
                    .and_then(|value| value.strip_suffix(".service"))
                    .is_some_and(|value| !value.is_empty()),
            "The host named another console unit; it was left alone."
        );
        crate::process::finish_console_stop(
            name,
            || {
                crate::process::command_output(
                    Command::new(crate::SYSTEMCTL_PATH).args([
                        "show",
                        "--property=ActiveState",
                        "--value",
                        "--",
                        name,
                    ]),
                    "Observe SeedDesk's console login",
                )
            },
            || watchdog.expired(natural_exit_deadline),
            || watchdog.expired(deadline),
            || {
                eprintln!("SeedDesk's console opener did not exit after login cleanup; stopping its remaining unit: {name}.");
                let output = crate::process::output(
                    Command::new(crate::SYSTEMCTL_PATH).args(["stop", "--no-block", "--", name]),
                    "Close SeedDesk's console login",
                )?;
                ensure!(
                    output.status.success(),
                    "SeedDesk's console login could not close."
                );
                Ok(())
            },
            || {
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt systemd unit states have no readiness descriptor
                // here; the shared loop is tested with injected time/observations.
                std::thread::sleep(std::time::Duration::from_millis(100));
            },
        )?;
    }
    result?;
    println!("SeedDesk's login ended; its console opener returns to the parallel host session, or the display manager shows its login screen.");
    Ok(())
}

pub(crate) fn recover() -> Result<()> {
    let output = crate::process::output(
        Command::new(crate::SYSTEMCTL_PATH).args(["stop", "seeddesk-background-work.service"]),
        "Stop SeedDesk's background work before cleanup",
    )?;
    ensure!(
        output.status.success(),
        "SeedDesk's background work could not stop before cleanup."
    );
    fixed("--maintenance-recover", "finish its retained cleanup")
}

/// Whose SeedDesk's shared operation lock may be (`operation_lock::LockOwners`):
/// the installed desktop account or, before setup has installed one, the
/// account root acts for, which setup names in `SUDO_UID`.
pub(crate) fn lock_owners(
    root: fn(u32) -> bool,
) -> Result<seeddesk_root_controller::operation_lock::LockOwners> {
    // sudo from a root shell names UID 0, which is no desktop account.
    let acting = match std::env::var_os("SUDO_UID") {
        None => None,
        Some(uid) => Some(
            uid.to_str()
                .and_then(|uid| uid.parse::<u32>().ok())
                .context("SUDO_UID is not a UID.")?,
        )
        .filter(|uid| *uid != 0),
    };
    let account = match fs::symlink_metadata(ACCOUNT_RECORD) {
        Ok(_) => Some(installed_record()?.1),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => acting,
        Err(error) => return Err(error).context("inspect SeedDesk's installed account record"),
    };
    Ok(seeddesk_root_controller::operation_lock::LockOwners {
        root,
        account,
        acting,
    })
}

const ACCOUNT_RECORD: &str = "/usr/lib/seeddesk/spawner/account-v1";

/// The installed account record's name and UID, without asking NSS.
fn installed_record() -> Result<(String, u32)> {
    let path = Path::new(ACCOUNT_RECORD);
    crate::trust::verify_stable_system_regular_file(path, "installed desktop account")?;
    ensure!(
        fs::symlink_metadata(path)?.len() <= 1024,
        "SeedDesk's installed account record is damaged."
    );
    let text = fs::read_to_string(path)?;
    let fields: Vec<_> = text.lines().collect();
    ensure!(
        text.len() <= 1024 && fields.len() == 3 && fields[0] == "1",
        "SeedDesk's installed account record is damaged."
    );
    let uid = fields[2].parse::<u32>()?;
    ensure!(uid != 0, "SeedDesk's desktop account cannot be root.");
    Ok((fields[1].to_owned(), uid))
}

fn installed_account() -> Result<crate::identity::Account> {
    let (user, uid) = installed_record()?;
    let account = crate::identity::by_uid(uid)?;
    ensure!(
        account.user == user,
        "SeedDesk's installed account changed in NSS."
    );
    Ok(account)
}

fn account_command(arguments: &[&str]) -> Result<Command> {
    // This root-owned bridge is allowed to contain account-controller code,
    // because the kernel executes it only after every root credential drops.
    crate::trust::verify_stable_system_executable(
        Path::new(ACCOUNT_BRIDGE),
        "installed account bridge",
    )?;
    let account = installed_account()?;
    let uid = account.uid;
    let gid = account.gid;
    let parent_pid = std::process::id() as libc::pid_t;
    let mut command = Command::new(ACCOUNT_BRIDGE);
    command
        .args(arguments)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::null());
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0
                || libc::prctl(libc::PR_SET_KEEPCAPS, 0) != 0
                || libc::setgroups(0, std::ptr::null()) != 0
                || libc::setresgid(gid, gid, gid) != 0
                || libc::setresuid(uid, uid, uid) != 0
                || libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_CLEAR_ALL,
                    0,
                    0,
                    0,
                ) != 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                || libc::getppid() != parent_pid
            {
                return Err(std::io::Error::last_os_error());
            }
            crate::process::clear_capabilities()?;
            crate::process::close_descriptors()
        });
    }
    Ok(command)
}

pub(crate) fn account_uninstall(options: &crate::uninstall::Options, dry_run: bool) -> Result<()> {
    let mut arguments = vec!["--maintenance-account-uninstall-v1"];
    arguments.extend(options.account_arguments(dry_run));
    ensure!(
        account_command(&arguments)?.status()?.success(),
        "The account removal was refused; root installation remains available for repair."
    );
    Ok(())
}

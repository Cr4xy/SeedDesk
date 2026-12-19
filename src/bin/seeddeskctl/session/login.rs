//! Account login holder and fixed console-unit administration.
use crate::session::identity::SessionIdentity;
use anyhow::{ensure, Context, Result};
use seeddesk::{SYSTEMCTL_PATH, VT_NUMBER};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Fixed host-package template. Instances use systemd-escaped NSS account names.
pub(crate) const CONSOLE_LOGIN_TEMPLATE_PATH: &str = concat!(
    "/",
    seeddesk_core::seeddesk_location!(CONSOLE_LOGIN_TEMPLATE_RELATIVE_PATH)
);
pub(crate) const CONSOLE_LOGIN_ENTRY_PATH: &str = concat!(
    "/",
    seeddesk_core::seeddesk_location!(CONSOLE_LOGIN_ENTRY_RELATIVE_PATH)
);

/// Escaping is shared with the Mutator's journal snapshot parser.
pub(crate) fn console_login_unit(user: &str) -> Result<String> {
    ensure!(
        seeddesk::authentication::identity::supported_name(user),
        "invalid console login account"
    );
    seeddesk::authentication::identity::console_login_unit(user)
        .context("the console login account name is too long for a systemd instance")
}

/// Runtime mask placed during package removal so running instances stay backed until configure or
/// reboot.
pub(crate) const CONSOLE_LOGIN_REMOVAL_MASK_PATH: &str =
    "/run/systemd/system/seeddesk-login@.service";

/// Before replacing anything, tell a terminal launch exactly which approved
/// package setup it needs. Existing and display-manager logins need no new
/// console unit, so this check never refuses those logins or a restart in one.
pub(crate) fn require_console_login_package() -> Result<()> {
    console_login_package_ready(
        Path::new(CONSOLE_LOGIN_TEMPLATE_PATH),
        Path::new(CONSOLE_LOGIN_ENTRY_PATH),
        Path::new(CONSOLE_LOGIN_REMOVAL_MASK_PATH),
    )
}

/// Interrupted package removal can leave the mask standing while template and entry files still
/// exist.
fn console_login_package_ready(template: &Path, entry: &Path, removal_mask: &Path) -> Result<()> {
    ensure!(template.is_file() && entry.is_file(),
        "SeedDesk's fixed console login unit is not installed. Run sudo make run-fast from your SeedDesk checkout before opening a new VT9 login.");
    ensure!(std::fs::symlink_metadata(removal_mask).is_err(),
        "New SeedDesk console logins are switched off because removing SeedDesk's host package did not finish. Run sudo systemctl unmask --runtime seeddesk-login@.service, or restart the computer, then try again.");
    Ok(())
}

/// The executable name that selects the session-holding personality.
pub(crate) const SESSION_PROGRAM_NAME: &str = "seeddesk-session";
pub(crate) use seeddesk::locations::broker_mode::LaunchMode;

/// One launch-boundary selector for console, restart and display-manager entry.
/// The frozen PATH-only handoff needs no environment to find this authority.
pub(crate) fn launch_mode() -> Result<LaunchMode> {
    seeddesk::locations::broker_mode::read()
}

pub(crate) const ACCOUNT_RUNTIME_ROOT: &str = "/run/user";

/// The bus of the account's user manager below `runtime_root`: a socket the
/// account owns, never a link. Without one the account has no user manager.
pub(crate) fn account_user_manager_bus(runtime_root: &Path, uid: u32) -> Result<PathBuf> {
    let runtime = runtime_root.join(uid.to_string());
    let bus = runtime.join("bus");
    let usable = std::fs::symlink_metadata(&bus)
        .is_ok_and(|metadata| metadata.file_type().is_socket() && metadata.uid() == uid)
        && std::fs::symlink_metadata(&runtime)
            .is_ok_and(|metadata| metadata.is_dir() && metadata.uid() == uid);
    ensure!(
        usable,
        "SeedDesk could not reach your user session manager at {}, so it cannot open or close its VT9 login. Log in to your desktop, then run sudo make run-fast from a terminal there.",
        bus.display()
    );
    Ok(bus)
}

/// Run via the user manager so polkit evaluates the graphical session rather than sudo's seatless
/// root session (e.g. Fedora pam_systemd).
fn account_console_unit_command(
    runtime_root: &Path,
    uid: u32,
    verb: &str,
    unit: &str,
) -> Result<Command> {
    let bus = account_user_manager_bus(runtime_root, uid)?;
    let mut command = Command::new(seeddesk::SYSTEMD_RUN_PATH);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", runtime_root.join(uid.to_string()))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", bus.display()),
        )
        .stdin(Stdio::null())
        .current_dir("/")
        .args([
            "--user",
            "--quiet",
            "--wait",
            "--collect",
            "--pipe",
            "--service-type=exec",
            "--",
        ])
        .args([SYSTEMCTL_PATH, "--no-ask-password", verb, unit]);
    Ok(command)
}

pub(crate) fn account_console_unit(
    uid: u32,
    verb: &str,
    unit: &str,
    operation: &str,
) -> Result<()> {
    ensure!(
        matches!(verb, "start" | "stop"),
        "the console login unit is only started or stopped"
    );
    let status = account_console_unit_command(Path::new(ACCOUNT_RUNTIME_ROOT), uid, verb, unit)?
        .status()
        .with_context(|| operation.to_owned())?;
    ensure!(status.success(), "{operation} failed with {status}");
    Ok(())
}

fn verify_account_console_login(
    identity: &SessionIdentity,
    layout: &seeddesk::locations::RuntimeLocations,
    query_login: impl FnOnce(&Path) -> std::io::Result<(u32, seeddesk::login_session::LoginSession)>,
) -> Result<()> {
    ensure!(
        layout.uid() == identity.uid,
        "the selected account layout does not belong to this account"
    );
    let (registered_uid, login) = query_login(layout.runtime_directory())
        .context("verify the opened account console login")?;
    ensure!(
        registered_uid == identity.uid,
        "the opened account console login belongs to another account"
    );
    ensure!(
        login.vt == VT_NUMBER,
        "account broker reported ready on another VT (VT{}, expected VT{VT_NUMBER})",
        login.vt
    );
    Ok(())
}

fn open_account_console_with(
    identity: &SessionIdentity,
    layout: &seeddesk::locations::RuntimeLocations,
    start_unit: impl FnOnce(u32, &str) -> Result<()>,
    query_login: impl FnOnce(&Path) -> std::io::Result<(u32, seeddesk::login_session::LoginSession)>,
) -> Result<()> {
    let unit = console_login_unit(&identity.user)?;
    start_unit(identity.uid, &unit)?;
    verify_account_console_login(identity, layout, query_login)?;
    println!("SeedDesk's account broker is ready on VT{VT_NUMBER}");
    Ok(())
}

pub(crate) fn open_account_console(
    identity: &SessionIdentity,
    layout: &seeddesk::locations::RuntimeLocations,
) -> Result<()> {
    open_account_console_with(
        identity,
        layout,
        |uid, unit| {
            account_console_unit(
                uid,
                "start",
                unit,
                "open the account broker's fixed PAM login",
            )
        },
        seeddesk::session_supervisor::login,
    )
}

pub(crate) fn running_as_session_program() -> bool {
    std::fs::read_link("/proc/self/exe").is_ok_and(|executable| {
        executable.file_name() == Some(std::ffi::OsStr::new(SESSION_PROGRAM_NAME))
    })
}

/// Supervise the login's broker, or hold a display manager's login open.
pub(crate) fn hold_login() -> Result<()> {
    ensure!(
        std::env::args_os().count() == 1,
        "the SeedDesk session program accepts no arguments"
    );
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "the SeedDesk session program runs as the desktop user, never as root"
    );
    // SAFETY: plain signal-mask and disposition calls on this single-threaded
    // process before it does anything else.
    unsafe {
        let mut ending: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut ending);
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            libc::sigaddset(&mut ending, signal);
            libc::signal(signal, libc::SIG_DFL);
        }
        if libc::sigprocmask(libc::SIG_UNBLOCK, &ending, std::ptr::null_mut()) != 0 {
            return Err(std::io::Error::last_os_error())
                .context("restore the signals that end a login");
        }
    }
    let mode = launch_mode()?;
    ensure!(
        mode == LaunchMode::Account,
        "{}",
        seeddesk::locations::broker_mode::MISSING_RECORD_GUIDANCE
    );
    ensure!(
        std::fs::metadata("/proc/self/exe")?.uid() == unsafe { libc::geteuid() },
        "the account session holder must be account owned"
    );
    // Root starts the login's supervisor with its route named; a display
    // manager starts this program as its session, which asks root for one.
    if std::env::var_os(seeddesk::session_supervisor::SUPERVISOR_ENV).is_some() {
        super::account::supervise()
    } else {
        super::account::hold_display_manager_login()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_instances_preserve_nss_names_through_systemd_escaping() {
        for (user, expected) in [
            ("seedtest", "seeddesk-login@seedtest.service"),
            ("a-b@domain", "seeddesk-login@a\\x2db\\x40domain.service"),
            (".user", "seeddesk-login@\\x2euser.service"),
            ("A_b.c", "seeddesk-login@A_b.c.service"),
        ] {
            assert_eq!(console_login_unit(user).unwrap(), expected);
        }
        assert!(console_login_unit("user/name").is_err());
        assert!(console_login_unit("").is_err());
    }

    #[test]
    fn a_standing_removal_mask_refuses_a_new_console_login_plainly() {
        let root = tempfile::tempdir().unwrap();
        let template = root.path().join("seeddesk-login@.service");
        let entry = root.path().join("console-login");
        let mask = root.path().join("mask").join("seeddesk-login@.service");
        seeddesk_atomic_file::write(&template, "").unwrap();
        seeddesk_atomic_file::write(&entry, "").unwrap();
        console_login_package_ready(&template, &entry, &mask).unwrap();

        std::fs::create_dir(mask.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/dev/null", &mask).unwrap();
        let refusal = console_login_package_ready(&template, &entry, &mask)
            .unwrap_err()
            .to_string();
        assert_eq!(refusal, "New SeedDesk console logins are switched off because removing SeedDesk's host package did not finish. Run sudo systemctl unmask --runtime seeddesk-login@.service, or restart the computer, then try again.");

        std::fs::remove_file(&template).unwrap();
        let refusal = console_login_package_ready(&template, &entry, &mask)
            .unwrap_err()
            .to_string();
        assert!(refusal.starts_with("SeedDesk's fixed console login unit is not installed."));
    }

    fn runtime_root() -> (tempfile::TempDir, u32) {
        let root = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        std::fs::create_dir(root.path().join(uid.to_string())).unwrap();
        (root, uid)
    }

    #[test]
    fn the_console_unit_is_asked_of_the_accounts_own_user_manager_whatever_session_the_launch_is_in(
    ) {
        let (root, uid) = runtime_root();
        let runtime = root.path().join(uid.to_string());
        let _bus = std::os::unix::net::UnixListener::bind(runtime.join("bus")).unwrap();
        // Covers measured callers (desktop terminal, seatless SSH, Fedora sudo's pam_systemd
        // seatless root session, and Ubuntu/Mint/Arch sudo inheriting terminal placement).
        // Environment is cleared to the account's runtime dir and user bus so caller session vars
        // never leak.
        for (verb, unit) in [
            ("stop", "seeddesk-login@seedtest.service"),
            ("start", "seeddesk-login@a\\x2db.service"),
        ] {
            let command = account_console_unit_command(root.path(), uid, verb, unit).unwrap();
            assert_eq!(command.get_program(), seeddesk::SYSTEMD_RUN_PATH);
            let arguments: Vec<_> = command
                .get_args()
                .map(|value| value.to_str().unwrap())
                .collect();
            assert_eq!(
                arguments,
                [
                    "--user",
                    "--quiet",
                    "--wait",
                    "--collect",
                    "--pipe",
                    "--service-type=exec",
                    "--",
                    SYSTEMCTL_PATH,
                    "--no-ask-password",
                    verb,
                    unit
                ]
            );
            let environment: Vec<_> = command
                .get_envs()
                .map(|(name, value)| {
                    (
                        name.to_str().unwrap().to_owned(),
                        value.map(|value| value.to_str().unwrap().to_owned()),
                    )
                })
                .collect();
            assert_eq!(
                environment,
                [
                    (
                        "DBUS_SESSION_BUS_ADDRESS".to_owned(),
                        Some(format!("unix:path={}", runtime.join("bus").display()))
                    ),
                    ("PATH".to_owned(), Some("/usr/bin:/bin".to_owned())),
                    (
                        "XDG_RUNTIME_DIR".to_owned(),
                        Some(runtime.display().to_string())
                    ),
                ]
            );
            assert_eq!(command.get_current_dir(), Some(Path::new("/")));
        }
    }

    #[test]
    fn without_the_accounts_user_manager_the_console_unit_is_refused_plainly() {
        let (root, uid) = runtime_root();
        let runtime = root.path().join(uid.to_string());
        let refusal = |root: &Path| {
            account_console_unit_command(root, uid, "stop", "seeddesk-login@seedtest.service")
                .err()
                .map(|error| error.to_string())
        };
        assert!(refusal(root.path())
            .unwrap()
            .contains("could not reach your user session manager"));
        seeddesk_atomic_file::write(runtime.join("bus"), b"").unwrap();
        assert!(refusal(root.path()).is_some());
        std::fs::remove_file(runtime.join("bus")).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(elsewhere.path().join("bus")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("bus"), runtime.join("bus")).unwrap();
        assert!(refusal(root.path()).is_some());
        assert!(refusal(&root.path().join("absent")).is_some());
        assert!(
            account_console_unit(uid, "restart", "seeddesk-login@seedtest.service", "restart")
                .is_err()
        );
    }

    #[test]
    fn the_account_packages_login_unit_waits_for_its_broker_without_a_clock() {
        // Unit must set no TimeoutStartSec/TimeoutSec: `open_account_console` waits via `systemctl
        // start` for broker readiness or exit, so a timeout would fail on a busy machine (root
        // package copy is tested by console opener tests).
        let unit = include_str!("seeddesk-login@.service");
        let bounds: Vec<&str> = unit
            .lines()
            .filter(|line| line.starts_with("TimeoutStartSec=") || line.starts_with("TimeoutSec="))
            .collect();
        assert_eq!(bounds, ["TimeoutStartSec=infinity"]);
    }

    #[test]
    fn open_account_console_verifies_assigned_vt_through_supervisor_login() {
        let home = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = seeddesk::locations::RuntimeLocations::test_account(uid, home.path());
        let identity = SessionIdentity {
            user: "seedtest".into(),
            uid,
            gid: uid,
            home: home.path().to_path_buf(),
        };
        let assigned_session = |vt: u8| seeddesk::login_session::LoginSession {
            id: "42".into(),
            leader: 1234,
            leader_start_ticks: 5678,
            vt,
            greeter_seat: None,
        };

        // Succeeds based on the supervisor's verified VT assignment in the
        // selected RuntimeLocations, without consulting /sys/class/tty/tty0/active
        // (so switching back to the parallel desktop after readiness stays valid).
        let started = std::cell::RefCell::new(None);
        let queried_runtime = std::cell::RefCell::new(None);
        open_account_console_with(
            &identity,
            &layout,
            |start_uid, unit| {
                *started.borrow_mut() = Some((start_uid, unit.to_owned()));
                Ok(())
            },
            |runtime| {
                *queried_runtime.borrow_mut() = Some(runtime.to_path_buf());
                Ok((uid, assigned_session(VT_NUMBER)))
            },
        )
        .unwrap();
        assert_eq!(
            *started.borrow(),
            Some((uid, "seeddesk-login@seedtest.service".to_owned()))
        );
        assert_eq!(
            queried_runtime.borrow().as_deref(),
            Some(layout.runtime_directory())
        );

        let error = open_account_console_with(
            &identity,
            &layout,
            |_, _| Ok(()),
            |_| Ok((uid, assigned_session(2))),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("account broker reported ready on another VT"),
            "{error:#}"
        );

        let error = open_account_console_with(
            &identity,
            &layout,
            |_, _| Ok(()),
            |_| Ok((uid.saturating_add(1), assigned_session(VT_NUMBER))),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("belongs to another account"),
            "{error:#}"
        );

        let foreign =
            seeddesk::locations::RuntimeLocations::test_account(uid.wrapping_add(1), home.path());
        let error = open_account_console_with(
            &identity,
            &foreign,
            |_, _| Ok(()),
            |_| panic!("mismatched layout must not query supervisor"),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("does not belong to this account"),
            "{error:#}"
        );

        let error = open_account_console_with(
            &identity,
            &layout,
            |_, _| Ok(()),
            |_| Err(std::io::Error::other("supervisor unreachable")),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("supervisor unreachable"));

        let error = open_account_console_with(
            &identity,
            &layout,
            |_, _| anyhow::bail!("unit failed to start"),
            |_| panic!("failed console unit start must not query supervisor"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("unit failed to start"));
    }
}

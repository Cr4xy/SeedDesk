//! One login's preparation, done once by root before any account code of the
//! login runs: the session view, the delegated groups, the login record, the
//! confined session guard and the account's session supervisor. Afterwards
//! the supervisor starts, watches and restarts the broker as the account; no
//! root process serves the login.
use super::{login::Facts, mounts, policy::Account, spawn, sys, wire::invalid};
use std::{
    ffi::{CStr, CString},
    fs, io,
    os::fd::{AsFd, BorrowedFd, OwnedFd, RawFd},
    path::Path,
};

/// How the login was opened, which decides what the supervisor holds.
pub enum Route {
    /// The fixed console opener's login: the supervisor reports readiness
    /// over `gate`, its standard input.
    Console { gate: OwnedFd },
    /// A display manager's login, with the seat its greeter can return to.
    DisplayManager { seat: Option<String> },
}

/// What the supervisor tells apart by these values; the account side states
/// the same names and numbers (`seeddesk_core::login_session`).
pub const SUPERVISOR_ENV: &str = "SEEDDESK_SESSION_SUPERVISOR";
pub const DESCRIPTORS_ENV: &str = "SEEDDESK_SESSION_DESCRIPTORS";
/// The descriptors the supervisor is born with: the session's private `/tmp`
/// at 3, the machine `/tmp` at 4, the machine X11 directory at 5 and the
/// guard's pidfd at `spawn::SUPERVISOR_GUARD_DESCRIPTOR`.
pub const DESCRIPTORS_VALUE: &str = "v1";
const PRIVATE_TEMPORARY: RawFd = 3;
const MACHINE_TEMPORARY: RawFd = 4;
const MACHINE_X11: RawFd = 5;
const DISPLAY_MANAGER_SEAT_ENV: &str = "SEEDDESK_DISPLAY_MANAGER_SEAT";
/// The login contract version this login was prepared with; the account
/// side states the same name (`seeddesk_core::spawner::LOGIN_CONTRACT_ENV`).
const LOGIN_CONTRACT_ENV: &str = "SEEDDESK_LOGIN_CONTRACT";
/// Where a display manager's seat objects live: LightDM's, the only greeter
/// SeedDesk returns to.
const SEAT_PREFIX: &str = "/org/freedesktop/DisplayManager/Seat";

/// The installed component's identity, stamped in at build.
pub const VERSION: &str = match option_env!("SEEDDESK_SPAWNER_ID") {
    Some(value) => value,
    None => "native-test-fixture",
};
/// Which installed code prepared the running login, read by the account to
/// tell whether an installed update waits for the next login: its version,
/// the supervisor's PID and start time, and the login's scope.
pub const RUNNING: &str = "/run/seeddesk/running-v1";

pub struct Started {
    pub supervisor: spawn::Supervisor,
}

/// A seat object path a display manager named: only its fixed prefix and a
/// seat number, never a free-form value.
pub fn valid_seat(seat: &str) -> bool {
    seat.strip_prefix(SEAT_PREFIX)
        .is_some_and(|n| !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Prepare the login `facts` names with login contract `contract` and start
/// its supervisor. Call it in a process of its own that ends afterwards: it
/// unshares that process's mount namespace, and the supervisor and guard
/// outlive it in their groups.
pub fn start(
    account: &mut Account,
    facts: &Facts,
    leader: &OwnedFd,
    checkout: &str,
    route: Route,
    contract: u32,
) -> io::Result<Started> {
    if ![
        super::capability::FIRST_LOGIN_CONTRACT,
        super::capability::LOGIN_CONTRACT,
    ]
    .contains(&contract)
    {
        return Err(invalid("a login contract this package does not serve"));
    }
    let protected = contract >= 2;
    account.adopt(facts.path())?;
    let view = mounts::prepare_session(account)?;
    super::login::publish(facts, &view.nonce)?;
    let groups = account.login_groups(protected)?;
    // A session scope is a sibling of the user manager, not of the job
    // slice within it. Protect this login without penalizing other users'
    // managers or changing the relative priority of jobs inside the slice.
    match protect_io(&account.scope, account.uid, systemctl) {
        Ok((desktop, services)) => eprintln!(
            "seeddesk-spawner: login_io_weights desktop_min={desktop} user_manager_max={services}"
        ),
        Err(error) => eprintln!(
            "seeddesk-spawner: login_io_protection_unavailable: {error}. Check I/O delegation for the account's user manager and the installed host package. Login continues."
        ),
    }
    if protected {
        // Before the supervisor and guard start: the scope must hold no
        // process of its own when its children get memory control.
        super::memory_protection::protect_best_effort(account);
    }
    // The login's own limits, as its PAM stack set them on the leader; a
    // leader that has ended starts no supervisor.
    let limits = spawn::login_limits(facts.leader)?;
    if super::login::ready(leader)? {
        return Err(invalid("the login's leader has ended"));
    }
    let home = home(account)?;
    let (input, kind, extra) = match route {
        Route::Console { gate } => (gate, "console", Vec::new()),
        Route::DisplayManager { seat } => {
            let mut extra = Vec::new();
            if let Some(seat) = seat {
                if !valid_seat(&seat) {
                    return Err(invalid("the display manager named an invalid seat"));
                }
                extra.push((DISPLAY_MANAGER_SEAT_ENV.to_owned(), seat));
            }
            (null()?, "display-manager", extra)
        }
    };
    let environment = environment(account, facts, &home, checkout, kind, extra, contract)?;
    let inherited = vec![
        (input, 0),
        (duplicate(std::io::stdout().as_fd())?, 1),
        (duplicate(std::io::stderr().as_fd())?, 2),
        (view.temporary, PRIVATE_TEMPORARY),
        (view.machine_temporary, MACHINE_TEMPORARY),
        (view.machine_x11, MACHINE_X11),
    ];
    let login = match kind {
        "console" => super::selinux::Login::Console,
        _ => super::selinux::Login::DisplayManager,
    };
    let supervisor = spawn::start_supervisor(
        account,
        &view.view,
        &groups,
        &limits,
        inherited,
        &environment,
        login,
    )?;
    publish_running(&supervisor, account)?;
    Ok(Started { supervisor })
}

fn publish_running(supervisor: &spawn::Supervisor, account: &Account) -> io::Result<()> {
    let ticks = std::fs::read_to_string(format!("/proc/{}/stat", supervisor.pid))?
        .rsplit_once(") ")
        .and_then(|(_, tail)| tail.split_whitespace().nth(19))
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| invalid("the supervisor has no start time"))?;
    super::login::publish_root_file(
        std::path::Path::new(RUNNING),
        &format!(
            "1\n{VERSION}\n{}\n{ticks}\n{}\n",
            supervisor.pid,
            account.scope.display()
        ),
    )
}

/// Retire the running record of the login this opener prepared, once it
/// ended; a record naming another login stays.
pub fn retire_running(account: &Account) -> io::Result<()> {
    match std::fs::read_to_string(RUNNING) {
        Ok(record) if record.lines().nth(4) == account.scope.to_str() => {
            std::fs::remove_file(RUNNING)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn environment(
    account: &Account,
    facts: &Facts,
    home: &str,
    checkout: &str,
    kind: &str,
    extra: Vec<(String, String)>,
    contract: u32,
) -> io::Result<Vec<CString>> {
    let user = account
        .user
        .to_str()
        .map_err(|_| invalid("the installed account name is not text"))?;
    let mut values = vec![
        ("PATH", "/usr/sbin:/usr/bin:/sbin:/bin".to_owned()),
        ("LANG", "C.UTF-8".to_owned()),
        ("HOME", home.to_owned()),
        ("USER", user.to_owned()),
        ("LOGNAME", user.to_owned()),
        ("XDG_RUNTIME_DIR", format!("/run/user/{}", account.uid)),
        ("XDG_SESSION_ID", facts.id.clone()),
        ("XDG_SEAT", facts.seat.clone()),
        ("XDG_VTNR", facts.vt.to_string()),
        ("XDG_SESSION_TYPE", "wayland".to_owned()),
        ("XDG_SESSION_CLASS", "user".to_owned()),
        ("XDG_SESSION_DESKTOP", "SeedDesk".to_owned()),
        ("XDG_CURRENT_DESKTOP", "SeedDesk".to_owned()),
        ("DESKTOP_SESSION", "SeedDesk".to_owned()),
        ("SEEDDESK_RUNTIME_LAYOUT", "account-v1".to_owned()),
        ("SEEDDESK_ACCOUNT_SESSION_DISPATCHED", "1".to_owned()),
        (SUPERVISOR_ENV, kind.to_owned()),
        (DESCRIPTORS_ENV, DESCRIPTORS_VALUE.to_owned()),
        ("SEEDDESK_LOGIN_SESSION_ID", facts.id.clone()),
        ("SEEDDESK_LOGIN_SESSION_LEADER", facts.leader.to_string()),
        ("SEEDDESK_SESSION_VT", facts.vt.to_string()),
        ("SEEDDESK_PROJECT_ROOT", checkout.to_owned()),
        (LOGIN_CONTRACT_ENV, contract.to_string()),
    ];
    let extra: Vec<_> = extra.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    values.extend(extra);
    values
        .into_iter()
        .map(|(key, value)| {
            CString::new(format!("{key}={value}"))
                .map_err(|_| invalid("a supervisor environment value contains NUL"))
        })
        .collect()
}

/// The account's NSS home, which the supervisor is told as `HOME`. Root
/// opens nothing below it.
fn home(account: &Account) -> io::Result<String> {
    let entry = unsafe { sys::getpwuid(account.uid) };
    if entry.is_null() {
        return Err(invalid("installed account has no NSS home"));
    }
    let entry = unsafe { &*entry };
    if unsafe { CStr::from_ptr(entry.name) } != account.user.as_c_str() {
        return Err(invalid("installed account NSS identity changed"));
    }
    let home = unsafe { CStr::from_ptr(entry.directory) }
        .to_str()
        .map_err(|_| invalid("installed account NSS home is not text"))?;
    if !home.starts_with('/') {
        return Err(invalid("installed account NSS home is not absolute"));
    }
    Ok(home.to_owned())
}

fn duplicate(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    sys::duplicate_at_least(fd, 3)
}

fn null() -> io::Result<OwnedFd> {
    Ok(std::fs::OpenOptions::new()
        .read(true)
        .open("/dev/null")?
        .into())
}

pub(super) fn systemctl(arguments: &[String]) -> io::Result<String> {
    let output = sys::host_command("/usr/bin/systemctl")
        .args(arguments)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "systemctl {} failed: {}",
            arguments.first().map(String::as_str).unwrap_or(""),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout).map_err(|_| invalid("systemctl answered with no text"))
}

const DESKTOP_IO_WEIGHT: u32 = 1000;

/// Check the kernel, including device overrides. An empty io.stat is
/// normal before the group's first request, a missing one is not.
fn io_weights(group: &Path) -> io::Result<(u32, u32)> {
    fs::read(group.join("io.stat"))?;
    let weights = fs::read_to_string(group.join("io.weight"))?;
    let mut range: Option<(u32, u32)> = None;
    for line in weights.lines() {
        let mut fields = line.split_whitespace();
        let key = fields.next().unwrap_or_default();
        let Some(weight) = fields
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| (1..=10000).contains(v))
        else {
            return Err(invalid("invalid kernel I/O weight"));
        };
        let valid_key = if range.is_none() {
            key == "default"
        } else {
            key.split_once(':').is_some_and(|(major, minor)| {
                major.parse::<u32>().is_ok() && minor.parse::<u32>().is_ok()
            })
        };
        if fields.next().is_some() || !valid_key {
            return Err(invalid("invalid kernel I/O weights"));
        }
        let (min, max) = range.unwrap_or((weight, weight));
        range = Some((min.min(weight), max.max(weight)));
    }
    range.ok_or_else(|| invalid("missing default I/O weight"))
}

fn protect_io(
    scope: &Path,
    uid: u32,
    mut run: impl FnMut(&[String]) -> io::Result<String>,
) -> io::Result<(u32, u32)> {
    let unit = scope
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("missing login scope"))?;
    let manager = scope.with_file_name(format!("user@{uid}.service"));
    let shown = run(&[
        "show".into(),
        "--property=IOWeight".into(),
        "--value".into(),
        "--".into(),
        unit.into(),
    ])?;
    let current = match shown.trim() {
        "" | "[not set]" | "18446744073709551615" => 100,
        value => value
            .parse::<u32>()
            .map_err(|_| invalid("unknown session I/O weight"))?,
    };
    if current < DESKTOP_IO_WEIGHT {
        run(&[
            "set-property".into(),
            "--runtime".into(),
            "--".into(),
            unit.into(),
            format!("IOWeight={DESKTOP_IO_WEIGHT}"),
        ])?;
    }
    let (desktop, _) = io_weights(scope)
        .map_err(|e| io::Error::other(format!("session io.weight or io.stat: {e}")))?;
    let (_, services) = io_weights(&manager)
        .map_err(|e| io::Error::other(format!("user manager io.weight or io.stat: {e}")))?;
    if desktop < DESKTOP_IO_WEIGHT || desktop <= services {
        return Err(invalid(&format!(
            "desktop I/O weight {desktop}, user manager {services}"
        )));
    }
    Ok((desktop, services))
}

/// The supervisor's descriptors stay distinct from every standard stream.
const _: () = assert!(PRIVATE_TEMPORARY > 2 && MACHINE_X11 < spawn::SUPERVISOR_GUARD_DESCRIPTOR);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_priority_is_at_the_session_fork_and_requires_kernel_evidence() {
        let root = tempfile::tempdir().unwrap();
        let scope = root.path().join("session-c7.scope");
        let manager = root.path().join("user@42.service");
        let put = |group: &Path, value: &str| {
            seeddesk_root_atomic_file::write(group.join("io.weight"), value.as_bytes()).unwrap()
        };
        for group in [&scope, &manager] {
            fs::create_dir(group).unwrap();
            seeddesk_root_atomic_file::write(group.join("io.stat"), b"").unwrap();
            put(group, "default 100\n");
        }
        let result = protect_io(&scope, 42, |args| {
            if args[0] == "show" {
                return Ok("[not set]\n".into());
            }
            assert_eq!(
                args,
                [
                    "set-property",
                    "--runtime",
                    "--",
                    "session-c7.scope",
                    "IOWeight=1000"
                ]
            );
            put(&scope, "default 1000\n");
            Ok(String::new())
        })
        .unwrap();
        assert_eq!(result, (1000, 100));
        let check = || {
            protect_io(&scope, 42, |args| {
                assert_eq!(args[0], "show");
                Ok("2000\n".into())
            })
        };
        put(&scope, "default 2000\n");
        assert_eq!(check().unwrap(), (2000, 100));
        put(&manager, "default 100\n8:0 2000\n");
        assert!(check().is_err());
        put(&manager, "default 100\n");
        for ignored in ["default 100\n", "default 2000\n8:0 10\n", "8:0 1000\n", ""] {
            put(&scope, ignored);
            assert!(check().is_err());
        }
        put(&scope, "default 2000\n");
        fs::remove_file(manager.join("io.stat")).unwrap();
        assert!(check().is_err());
    }

    #[test]
    fn only_a_numbered_seat_object_reaches_the_supervisor() {
        assert!(valid_seat("/org/freedesktop/DisplayManager/Seat0"));
        assert!(valid_seat("/org/freedesktop/DisplayManager/Seat12"));
        for refused in [
            "",
            "/org/freedesktop/DisplayManager/Seat",
            "/org/freedesktop/DisplayManager/Seat0/x",
            "/org/freedesktop/DisplayManager/SeatA",
            "/org/freedesktop/DisplayManager/Seat12345678901",
            "Seat0",
        ] {
            assert!(!valid_seat(refused), "{refused}");
        }
    }
}

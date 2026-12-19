//! A protected login (login contract 2): the broker's group
//! `seeddesk/seeddesk-generation` keeps a floor of memory the kernel neither
//! reclaims nor swaps out while other work presses on memory, page cache and
//! disk, so the desktop does not freeze while its own pages are read back in.
//!
//! cgroup v2 honours a group's `memory.min` and `memory.low` only up to what
//! every ancestor is given, so the same protection is raised on `user.slice`,
//! `user-<uid>.slice` and the login scope through systemd runtime properties,
//! never lowering a larger value an administrator chose, and written on
//! `seeddesk` and its broker group directly. Their children get memory control
//! only once no process stands directly in the scope or in `seeddesk`, which
//! is why the login's PAM leader and a display manager's session program move
//! to `login-leader`. Only the broker claims a hard floor. The login also
//! carries room for one soft frontend allowance below the applications group.
//!
//! Protection is best effort, like background work: a host that cannot give a
//! login scope memory control logs why and the login continues unprotected.
//!
//! The raised floors are runtime properties: systemd drops the scope's with
//! the scope, the user slice's with the slice when it is transient, and
//! `user.slice`'s at reboot. Nothing lowers them at logout, which could undo
//! an administrator's later change and has no root process left to run it on
//! a display manager's login. Every protected login raises the same values,
//! and protection covers only memory a group uses, so a floor left without a
//! SeedDesk login below it protects only what its slice still uses.
use super::{
    background_policy::{lists_controller, physical_memory_bytes},
    policy::{self, Account},
    session::systemctl,
    wire::invalid,
};
use std::{
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

const MIB: u64 = 1 << 20;
/// What `memory.min` never exceeds: about what the broker and its desktop
/// generation keep resident.
const MIN_CEILING: u64 = 1024 * MIB;
/// The broker's previous soft budget stays intact even on small machines.
const BROKER_LOW_CEILING: u64 = 1024 * MIB;
/// How many times the scope's processes are moved before one that keeps
/// arriving is given up on; nothing of the login forks while it is prepared.
const VACATE_PASSES: usize = 16;
const ESRCH: i32 = 3;

/// One login's protection, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Protection {
    pub min: u64,
    pub low: u64,
}

/// The protection on a host with `total` bytes of memory: `memory.min` is the
/// smaller of 1 GiB and 5 % of it. Allow the same amount of soft protection
/// for a frontend in addition to the broker's 10 % (at most 1 GiB).
pub fn protection_for(total: u64) -> Protection {
    let min = MIN_CEILING.min(total / 20) / MIB * MIB;
    Protection {
        min,
        low: BROKER_LOW_CEILING.min(total / 10) / MIB * MIB + min,
    }
}

/// Protect the login `account` adopted, or log why it stays unprotected.
pub fn protect_best_effort(account: &Account) {
    match protect(account) {
        Ok(protection) => eprintln!(
            "seeddesk-spawner: login_memory_protected min={} low={}",
            protection.min, protection.low
        ),
        Err(error) => eprintln!(
            "seeddesk-spawner: login_memory_protection_unavailable: {error}; the login continues, but the desktop's memory is not protected from reclaim"
        ),
    }
}

fn protect(account: &Account) -> io::Result<Protection> {
    let total = physical_memory_bytes(&fs::read_to_string("/proc/meminfo")?)?;
    let leader = account.leader_group()?;
    protect_with(
        &account.scope,
        &policy::fd_path(&leader),
        account.uid,
        protection_for(total),
        systemctl,
        write_value,
    )
}

/// The protection steps in their required order, with systemd and the
/// kernel's control-file writes supplied. `leader` is the `login-leader`
/// group, already made.
fn protect_with(
    scope: &Path,
    leader: &Path,
    uid: u32,
    wanted: Protection,
    mut systemctl: impl FnMut(&[String]) -> io::Result<String>,
    mut write: impl FnMut(&Path, &str) -> io::Result<()>,
) -> io::Result<Protection> {
    let user = scope
        .parent()
        .ok_or_else(|| invalid("the login scope has no user slice"))?;
    let slice = user
        .parent()
        .ok_or_else(|| invalid("the login scope has no user.slice"))?;
    let scope_unit = scope
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("the login scope has no unit name"))?;
    // Outermost first: the service manager gives a unit memory control only
    // through its parents.
    for (unit, group) in [
        ("user.slice".to_owned(), slice),
        (format!("user-{uid}.slice"), user),
        (scope_unit.to_owned(), scope),
    ] {
        raise_floor(&unit, wanted, &mut systemctl)?;
        require_at_least(group, wanted)?;
    }
    if !lists_controller(
        &fs::read_to_string(scope.join("cgroup.controllers"))?,
        "memory",
    ) {
        return Err(invalid("the login scope has no memory control"));
    }
    let leader_procs = leader.join("cgroup.procs");
    vacate(
        || read_processes(&scope.join("cgroup.procs")),
        |pid| write(&leader_procs, &pid.to_string()),
    )?;
    let delegated = scope.join(std::ffi::OsStr::from_bytes(
        policy::DELEGATED_GROUP.to_bytes(),
    ));
    let broker = delegated.join(std::ffi::OsStr::from_bytes(policy::BROKER_GROUP.to_bytes()));
    // The scope first: its children only then offer memory control to theirs.
    enable_memory(scope, &mut write)?;
    enable_memory(&delegated, &mut write)?;
    write_protection(&delegated, wanted, &mut write)?;
    write_protection(
        &broker,
        Protection {
            min: wanted.min,
            low: wanted.low - wanted.min,
        },
        &mut write,
    )?;
    Ok(wanted)
}

/// Raise `unit`'s `MemoryMin` and `MemoryLow` to `wanted` in systemd's
/// runtime properties, leaving each that is already as large.
fn raise_floor(
    unit: &str,
    wanted: Protection,
    systemctl: &mut impl FnMut(&[String]) -> io::Result<String>,
) -> io::Result<()> {
    let shown = systemctl(&[
        "show".into(),
        "--property=MemoryMin".into(),
        "--property=MemoryLow".into(),
        "--".into(),
        unit.into(),
    ])?;
    let raised = raised_properties(&shown, wanted)?;
    if raised.is_empty() {
        return Ok(());
    }
    let mut arguments = vec![
        "set-property".to_owned(),
        "--runtime".to_owned(),
        "--".to_owned(),
        unit.to_owned(),
    ];
    arguments.extend(raised);
    systemctl(&arguments).map(drop)
}

/// The properties of `shown` (`systemctl show` output) below `wanted`, as
/// `set-property` assignments. A value that is neither a byte count nor
/// `infinity` is refused, so nothing unread is overwritten.
fn raised_properties(shown: &str, wanted: Protection) -> io::Result<Vec<String>> {
    let mut raised = Vec::new();
    for (property, value) in [("MemoryMin", wanted.min), ("MemoryLow", wanted.low)] {
        let current = shown
            .lines()
            .find_map(|line| line.strip_prefix(property)?.strip_prefix('='))
            .and_then(|text| parse_amount(text, "infinity"))
            .ok_or_else(|| invalid(&format!("systemd named no readable {property}")))?;
        if current < value {
            raised.push(format!("{property}={value}"));
        }
    }
    Ok(raised)
}

/// A byte count, or `unlimited` (systemd's `infinity`, the kernel's `max`).
fn parse_amount(text: &str, unlimited: &str) -> Option<u64> {
    let text = text.trim();
    if text == unlimited {
        return Some(u64::MAX);
    }
    text.parse().ok()
}

fn read_amount(path: &Path) -> io::Result<u64> {
    parse_amount(&fs::read_to_string(path)?, "max")
        .ok_or_else(|| invalid(&format!("{} holds no amount", path.display())))
}

/// The kernel holds at least `wanted` for `group`.
fn require_at_least(group: &Path, wanted: Protection) -> io::Result<()> {
    if read_amount(&group.join("memory.min"))? < wanted.min
        || read_amount(&group.join("memory.low"))? < wanted.low
    {
        return Err(invalid(&format!(
            "systemd did not raise the protection of {}",
            group.display()
        )));
    }
    Ok(())
}

fn read_processes(procs: &Path) -> io::Result<Vec<i32>> {
    Ok(fs::read_to_string(procs)?
        .split_whitespace()
        .filter_map(|pid| pid.parse().ok())
        .collect())
}

/// Move every process `read` names until none is left; one that ended before
/// its move is gone already.
fn vacate(
    mut read: impl FnMut() -> io::Result<Vec<i32>>,
    mut move_process: impl FnMut(i32) -> io::Result<()>,
) -> io::Result<()> {
    for _ in 0..VACATE_PASSES {
        let processes = read()?;
        if processes.is_empty() {
            return Ok(());
        }
        for pid in processes {
            match move_process(pid) {
                Err(error) if error.raw_os_error() != Some(ESRCH) => return Err(error),
                _ => {}
            }
        }
    }
    Err(invalid(
        "processes kept arriving directly in the login scope",
    ))
}

fn enable_memory(
    group: &Path,
    write: &mut impl FnMut(&Path, &str) -> io::Result<()>,
) -> io::Result<()> {
    let subtree = group.join("cgroup.subtree_control");
    if !lists_controller(&fs::read_to_string(&subtree)?, "memory") {
        write(&subtree, "+memory")?;
    }
    if !lists_controller(&fs::read_to_string(&subtree)?, "memory") {
        return Err(invalid(&format!(
            "{} gives its children no memory control",
            group.display()
        )));
    }
    Ok(())
}

fn write_protection(
    group: &Path,
    wanted: Protection,
    write: &mut impl FnMut(&Path, &str) -> io::Result<()>,
) -> io::Result<()> {
    for (file, value) in [("memory.min", wanted.min), ("memory.low", wanted.low)] {
        let path = group.join(file);
        write(&path, &value.to_string())?;
        if read_amount(&path)? != value {
            return Err(invalid(&format!("{} did not keep {value}", path.display())));
        }
    }
    Ok(())
}

/// One write of a kernel control file, as the kernel takes it: whole, once.
fn write_value(path: &Path, value: &str) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .write_all(value.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap, path::PathBuf};

    const GIB: u64 = 1 << 30;

    #[test]
    fn protection_scales_with_the_host_and_stops_at_its_ceilings() {
        assert_eq!(
            protection_for(96 * GIB),
            Protection {
                min: GIB,
                low: 2 * GIB
            }
        );
        // 5 % and 10 % of 4 GiB, rounded down to whole mebibytes.
        assert_eq!(
            protection_for(4 * GIB),
            Protection {
                min: 204 * MIB,
                low: (409 + 204) * MIB
            }
        );
        // A MemTotal in kB that is no whole mebibyte still yields whole ones.
        let odd = protection_for(8_029_544 * 1024);
        assert_eq!((odd.min % MIB, odd.low % MIB), (0, 0));
        assert!(odd.min <= 8_029_544 * 1024 / 20 && odd.low - odd.min <= 8_029_544 * 1024 / 10);
        assert_eq!(protection_for(10 * GIB).min, 512 * MIB);
        assert_eq!(protection_for(10 * GIB).low, GIB + 512 * MIB);
        assert_eq!(protection_for(20 * GIB), protection_for(96 * GIB));
    }

    #[test]
    fn floors_only_ever_raise_and_refuse_what_they_cannot_read() {
        let wanted = Protection {
            min: 512 * MIB,
            low: GIB,
        };
        assert_eq!(
            raised_properties("MemoryMin=0\nMemoryLow=0\n", wanted).unwrap(),
            ["MemoryMin=536870912", "MemoryLow=1073741824"]
        );
        // An administrator's larger value, or no limit, stays as it is.
        assert_eq!(
            raised_properties("MemoryLow=infinity\nMemoryMin=2147483648\n", wanted).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            raised_properties("MemoryMin=536870912\nMemoryLow=1000\n", wanted).unwrap(),
            ["MemoryLow=1073741824"]
        );
        for unreadable in ["MemoryMin=0\n", "MemoryMin=[not set]\nMemoryLow=0\n", ""] {
            assert!(
                raised_properties(unreadable, wanted).is_err(),
                "{unreadable:?}"
            );
        }
    }

    #[test]
    fn a_floor_already_reached_asks_systemd_to_change_nothing() {
        let wanted = protection_for(96 * GIB);
        let mut calls = Vec::new();
        raise_floor("user.slice", wanted, &mut |arguments: &[String]| {
            calls.push(arguments.to_vec());
            Ok("MemoryMin=infinity\nMemoryLow=4294967296\n".to_owned())
        })
        .unwrap();
        assert_eq!(
            calls,
            [[
                "show",
                "--property=MemoryMin",
                "--property=MemoryLow",
                "--",
                "user.slice"
            ]]
        );
    }

    #[test]
    fn the_scope_is_emptied_whatever_arrives_meanwhile_and_ended_processes_are_skipped() {
        let scope = RefCell::new(vec![10, 11]);
        let leader = RefCell::new(Vec::new());
        vacate(
            || Ok(scope.borrow().clone()),
            |pid| {
                scope.borrow_mut().retain(|member| *member != pid);
                if pid == 10 {
                    // The leader forked before it moved: its child stays.
                    scope.borrow_mut().push(12);
                }
                if pid == 11 {
                    return Err(io::Error::from_raw_os_error(ESRCH));
                }
                leader.borrow_mut().push(pid);
                Ok(())
            },
        )
        .unwrap();
        assert!(scope.borrow().is_empty());
        assert_eq!(*leader.borrow(), [10, 12]);

        let refused = vacate(|| Ok(vec![10]), |_| Err(io::Error::from_raw_os_error(13)));
        assert_eq!(refused.unwrap_err().raw_os_error(), Some(13));
        assert!(vacate(|| Ok(vec![10]), |_| Ok(())).is_err());
    }

    fn put(path: &Path, body: &str) {
        seeddesk_root_atomic_file::write(path, body).unwrap();
    }
    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// A login scope as the kernel shows it, with `memory.min` and `memory.low`
    /// on every group the fixture's parents give memory control.
    fn fixture(root: &Path) -> PathBuf {
        let slice = root.join("user.slice");
        let user = slice.join("user-1000.slice");
        let scope = user.join("session-7.scope");
        let delegated = scope.join("seeddesk");
        let broker = delegated.join("seeddesk-generation");
        let leader = scope.join("login-leader");
        for group in [&slice, &user, &scope, &delegated, &broker, &leader] {
            fs::create_dir_all(group).unwrap();
            for (file, body) in [
                ("memory.min", "0\n"),
                ("memory.low", "0\n"),
                ("cgroup.subtree_control", ""),
                ("cgroup.controllers", "cpu io memory pids\n"),
                ("cgroup.procs", ""),
            ] {
                put(&group.join(file), body);
            }
        }
        put(&scope.join("cgroup.procs"), "42\n43\n");
        scope
    }

    /// The kernel's side of a control-file write as the fixture models it: a
    /// process written to a group's `cgroup.procs` leaves the scope, and
    /// `+memory` lists the controller.
    fn kernel<'a>(
        scope: &'a Path,
        writes: &'a RefCell<Vec<(PathBuf, String)>>,
    ) -> impl FnMut(&Path, &str) -> io::Result<()> + 'a {
        move |path, value| {
            writes.borrow_mut().push((
                path.strip_prefix(scope).unwrap().to_owned(),
                value.to_owned(),
            ));
            match path.file_name().and_then(|name| name.to_str()) {
                Some("cgroup.procs") => {
                    let pid: i32 = value.parse().unwrap();
                    let rest: Vec<_> = read_processes(&scope.join("cgroup.procs"))?
                        .into_iter()
                        .filter(|member| *member != pid)
                        .map(|member| format!("{member}\n"))
                        .collect();
                    put(&scope.join("cgroup.procs"), &rest.concat());
                    put(path, &format!("{}{pid}\n", read(path)));
                }
                Some("cgroup.subtree_control") => {
                    assert!(
                        read(&path.with_file_name("cgroup.procs")).is_empty(),
                        "a group holding processes gives its children no memory control"
                    );
                    put(path, &format!("{}\n", value.trim_start_matches('+')));
                }
                _ => put(path, &format!("{value}\n")),
            }
            Ok(())
        }
    }

    /// systemd as the fixture models it: `set-property` writes the unit's
    /// group's files, as the real manager does before it answers.
    fn manager<'a>(
        scope: &'a Path,
        calls: &'a RefCell<Vec<Vec<String>>>,
    ) -> impl FnMut(&[String]) -> io::Result<String> + 'a {
        let groups: BTreeMap<String, PathBuf> = [
            (
                "user.slice".to_owned(),
                scope.parent().unwrap().parent().unwrap().to_owned(),
            ),
            (
                "user-1000.slice".to_owned(),
                scope.parent().unwrap().to_owned(),
            ),
            ("session-7.scope".to_owned(), scope.to_owned()),
        ]
        .into();
        move |arguments| {
            calls.borrow_mut().push(arguments.to_vec());
            let unit = &arguments[arguments.iter().position(|a| a == "--").unwrap() + 1];
            let group = &groups[unit];
            if arguments[0] == "show" {
                let shown = |file: &str| match read(&group.join(file)).trim() {
                    "max" => "infinity".to_owned(),
                    amount => amount.to_owned(),
                };
                return Ok(format!(
                    "MemoryMin={}\nMemoryLow={}\n",
                    shown("memory.min"),
                    shown("memory.low")
                ));
            }
            for assignment in &arguments[4..] {
                let (property, value) = assignment.split_once('=').unwrap();
                let file = if property == "MemoryMin" {
                    "memory.min"
                } else {
                    "memory.low"
                };
                put(&group.join(file), value);
            }
            Ok(String::new())
        }
    }

    #[test]
    fn a_protected_login_raises_its_ancestors_then_moves_its_leader_then_protects_the_broker() {
        let root = tempfile::tempdir().unwrap();
        let scope = fixture(root.path());
        let slice = scope.parent().unwrap().parent().unwrap().to_owned();
        // An administrator already protects user.slice more.
        put(&slice.join("memory.min"), "2147483648\n");
        put(&slice.join("memory.low"), "max\n");
        let calls = RefCell::new(Vec::new());
        let writes = RefCell::new(Vec::new());
        let wanted = protection_for(96 * GIB);
        let protection = protect_with(
            &scope,
            &scope.join("login-leader"),
            1000,
            wanted,
            manager(&scope, &calls),
            kernel(&scope, &writes),
        )
        .unwrap();
        assert_eq!(protection, wanted);
        let setters: Vec<_> = calls
            .borrow()
            .iter()
            .filter(|call| call[0] == "set-property")
            .cloned()
            .collect();
        let raise = |unit: &str| {
            [
                "set-property",
                "--runtime",
                "--",
                unit,
                "MemoryMin=1073741824",
                "MemoryLow=2147483648",
            ]
            .map(str::to_owned)
            .to_vec()
        };
        assert_eq!(
            setters,
            [raise("user-1000.slice"), raise("session-7.scope")]
        );
        assert_eq!(read(&slice.join("memory.min")), "2147483648\n");
        let step = |path: &str, value: &str| (PathBuf::from(path), value.to_owned());
        assert_eq!(
            *writes.borrow(),
            [
                step("login-leader/cgroup.procs", "42"),
                step("login-leader/cgroup.procs", "43"),
                step("cgroup.subtree_control", "+memory"),
                step("seeddesk/cgroup.subtree_control", "+memory"),
                step("seeddesk/memory.min", "1073741824"),
                step("seeddesk/memory.low", "2147483648"),
                step("seeddesk/seeddesk-generation/memory.min", "1073741824"),
                step("seeddesk/seeddesk-generation/memory.low", "1073741824"),
            ]
        );
        assert_eq!(read(&scope.join("cgroup.procs")), "");
        assert_eq!(read(&scope.join("login-leader/cgroup.procs")), "42\n43\n");
    }

    #[test]
    fn a_scope_without_memory_control_keeps_its_leader_and_its_children_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let scope = fixture(root.path());
        put(&scope.join("cgroup.controllers"), "cpu io pids\n");
        let calls = RefCell::new(Vec::new());
        let writes = RefCell::new(Vec::new());
        let error = protect_with(
            &scope,
            &scope.join("login-leader"),
            1000,
            protection_for(96 * GIB),
            manager(&scope, &calls),
            kernel(&scope, &writes),
        )
        .unwrap_err();
        assert!(error.to_string().contains("no memory control"), "{error}");
        assert!(writes.borrow().is_empty());
        assert_eq!(read(&scope.join("cgroup.procs")), "42\n43\n");
    }

    #[test]
    fn a_floor_systemd_did_not_apply_stops_before_any_process_moves() {
        let root = tempfile::tempdir().unwrap();
        let scope = fixture(root.path());
        let writes = RefCell::new(Vec::new());
        let error = protect_with(
            &scope,
            &scope.join("login-leader"),
            1000,
            protection_for(96 * GIB),
            |arguments: &[String]| {
                Ok(if arguments[0] == "show" {
                    "MemoryMin=0\nMemoryLow=0\n".to_owned()
                } else {
                    String::new()
                })
            },
            kernel(&scope, &writes),
        )
        .unwrap_err();
        assert!(error.to_string().contains("did not raise"), "{error}");
        assert!(writes.borrow().is_empty());
    }
}

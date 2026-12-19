use crate::session::host::logind_session_ids_on_vt;
use anyhow::{bail, Context, Result};
use seeddesk::clock::Watchdog;
use seeddesk::launcher::parse_proc_stat;
use seeddesk::VT_NUMBER;
use std::collections::BTreeSet;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
#[cfg(test)]
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, thread};

/// Returns the cgroup path only if the broker's record names a logind session scope under
/// `/sys/fs/cgroup`. Anything else is rejected because callers kill every process inside the
/// returned cgroup.
#[cfg(test)]
pub(crate) fn recorded_login_session_scope(recorded: &str) -> Option<PathBuf> {
    let scope = Path::new(recorded.trim());
    let below_mount = scope.strip_prefix("/sys/fs/cgroup").ok()?;
    if below_mount.components().count() == 0
        || scope
            .components()
            .any(|component| component == std::path::Component::ParentDir)
    {
        return None;
    }
    let name = scope.file_name()?.to_str()?;
    let identity = name.strip_prefix("session-")?.strip_suffix(".scope")?;
    if identity.is_empty() || !identity.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    Some(scope.to_path_buf())
}

const TARGET_VT_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Allow time for D-state processes to finish disk I/O after cgroup.kill before treating a retiring
/// session as a collision.
const RETIRING_LOGIN_SESSION_TIMEOUT: Duration = Duration::from_secs(20);

/// Waits out a transient owner of VT9 before refusing it.
pub(crate) const TARGET_VT_COLLISION: Watchdog = Watchdog::named("controller.target_vt_collision");

#[cfg(test)]
pub(crate) fn only_retiring_login_session_remains(
    sessions: &BTreeSet<String>,
    processes: &BTreeSet<i32>,
    retiring_session: Option<&str>,
) -> bool {
    processes.is_empty()
        && retiring_session
            .is_some_and(|retiring| sessions.len() == 1 && sessions.contains(retiring))
}

/// Wait for logind and the kernel to retire VT users after closing the console unit; never
/// terminates other sessions.
pub(crate) fn wait_for_target_vt_release() -> Result<()> {
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt logind retirement and VT descriptor closure have no
    // readiness descriptor in this controller; the injected wait is tested
    let pause = thread::sleep;
    wait_for_target_vt_available_with(
        TARGET_VT_COLLISION.deadline(RETIRING_LOGIN_SESSION_TIMEOUT),
        target_vt_occupants,
        pause,
    )
}

/// Waits a bounded grace for a transient target-VT occupant, since `/proc` scans are point-in-time
/// and processes may close VT descriptors or exit on their own. Grants no ownership and terminates
/// nothing: persistent occupants are still preserved and refused.
pub(crate) fn wait_for_target_vt_available_with(
    deadline: Instant,
    occupants: impl FnMut() -> Result<(BTreeSet<String>, BTreeSet<i32>)>,
    pause: impl FnMut(Duration),
) -> Result<()> {
    wait_for_target_vt_available_with_clock(deadline, occupants, pause, || {
        TARGET_VT_COLLISION.now()
    })
}

pub(crate) fn wait_for_target_vt_available_with_clock(
    deadline: Instant,
    mut occupants: impl FnMut() -> Result<(BTreeSet<String>, BTreeSet<i32>)>,
    mut pause: impl FnMut(Duration),
    mut now: impl FnMut() -> Instant,
) -> Result<()> {
    loop {
        let (sessions, processes) = occupants()?;
        if sessions.is_empty() && processes.is_empty() {
            return Ok(());
        }
        let now = now();
        if now >= deadline {
            return refuse_target_vt_collision(&sessions, &processes);
        }
        pause(TARGET_VT_POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
    }
}

fn target_vt_occupants() -> Result<(BTreeSet<String>, BTreeSet<i32>)> {
    let sessions = logind_session_ids_on_vt(VT_NUMBER)?;
    let tty_metadata = fs::metadata(format!("/dev/tty{VT_NUMBER}"))?;
    let tty_number =
        i64::try_from(tty_metadata.rdev()).context("tty9 device number exceeds i64")?;
    let processes = target_vt_processes(tty_number)?;
    Ok((sessions, processes))
}

fn refuse_target_vt_collision(
    sessions: &BTreeSet<String>,
    processes: &BTreeSet<i32>,
) -> Result<()> {
    if !sessions.is_empty() || !processes.is_empty() {
        bail!(
            "SeedDesk's target VT{VT_NUMBER} is occupied by another session or process (logind sessions: {:?}; PIDs: {:?}). SeedDesk left it running and did not reclaim the VT. Close or move that session, return to the selected graphical session, and try again",
            sessions,
            processes
        );
    }
    Ok(())
}

fn target_vt_processes(tty_number: i64) -> Result<BTreeSet<i32>> {
    let mut processes = BTreeSet::new();
    let own_pid =
        i32::try_from(std::process::id()).context("controller PID exceeds Linux pid_t")?;
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let stat = match fs::read_to_string(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(_) => continue,
        };
        let process = match parse_proc_stat(pid, &stat) {
            Ok(process) => process,
            Err(_) => continue,
        };
        // Skip exited zombies because they still name the VT as their terminal while holding no
        // descriptor.
        if process.exited() {
            continue;
        }
        if pid != own_pid
            && (process.tty_number == tty_number || process_holds_device(pid, tty_number))
        {
            processes.insert(pid);
        }
    }
    Ok(processes)
}

fn process_holds_device(pid: i32, device_number: i64) -> bool {
    fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            fs::metadata(entry.path()).is_ok_and(|metadata| {
                metadata.file_type().is_char_device()
                    && i64::try_from(metadata.rdev()) == Ok(device_number)
            })
        })
    })
}

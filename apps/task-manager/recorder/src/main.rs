//! The history of another machine, kept on that machine.
//!
//! Task Manager watches another machine over SSH only while a window shows
//! it, so on its own it knows nothing of the minutes before. This program is
//! what the person installs there to change that: a user service that reads
//! the machine once a second, exactly as this computer's own background
//! measurement does, and keeps the same nearly three hours of history in the
//! same one-line-per-reading format. When a window opens that machine, the
//! connection sends the file and the window reads it as it reads its own.
//!
//! It is built on the window's measuring crate itself (`task-manager-metrics`:
//! the monitors, the disks, and the history format) and on nothing that needs
//! a desktop, so a server with no graphical libraries runs it. Drive lifetime is read by
//! the window over the connection, not kept here: it is not history.

#![forbid(unsafe_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use task_manager_metrics::history::{self, HistoryLog, INTERVAL};
use task_manager_metrics::storage;
use task_manager_metrics::system::{MachineMonitor, Monitor};

/// Where the history is kept, below the account's state directory. The window
/// asks for exactly this file over the connection.
const DIRECTORY: &str = "seeddesk-task-manager-recorder";
/// The name the window's `remote` module asks for; a change to the lines' format gives it a new
/// one. The window's own measurement on its own machine numbers its files separately.
const HISTORY: &str = "history-v13.log";

fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        eprintln!(
            "task-manager-recorder takes no arguments: it keeps this machine's history for Task Manager"
        );
        return ExitCode::from(2);
    }
    match record() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("task-manager-recorder: {error}");
            ExitCode::FAILURE
        }
    }
}

fn directory() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
                .map(|home| home.join(".local/state"))
        })?;
    Some(state.join(DIRECTORY))
}

fn record() -> Result<(), String> {
    let directory =
        directory().ok_or("this account has no home directory to keep the history in")?;
    std::fs::create_dir_all(&directory)
        .and_then(|()| std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)))
        .map_err(|error| {
            format!(
                "cannot keep the history in {}: {error}",
                directory.display()
            )
        })?;
    // One machine has one history because one user service runs it:
    // systemd starts it once and again only after it has ended.
    let mut log = HistoryLog::new(directory.join(HISTORY));
    let mut machine_monitor = MachineMonitor::new(storage::Monitor::without_provider());
    let mut process_monitor = Monitor::new();
    let mut due = Instant::now();
    loop {
        let machine = machine_monitor.refresh();
        let processes = process_monitor
            .refresh_with_graphics(machine.processors(), machine_monitor.graphics_processes());
        log.push(history::sample_of(
            &machine,
            &processes.rows,
            &processes.recent_network,
            processes.network_recorded,
            history::now_seconds(),
        ));
        due += INTERVAL;
        let now = Instant::now();
        // A machine that stopped this process for a while has missed those
        // readings; taking them all at once would state seconds that never
        // passed between them.
        if due <= now {
            due = now + INTERVAL;
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the next reading is due at a set interval of wall
        // time that nothing on the machine announces
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
}

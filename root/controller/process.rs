use anyhow::{ensure, Context, Result};
use std::{
    os::unix::process::CommandExt,
    process::{Command, Output, Stdio},
};

pub fn require_root(operation: &str) -> Result<()> {
    ensure!(
        rustix::process::geteuid().is_root(),
        "{operation} needs sudo from your own terminal"
    );
    Ok(())
}

pub fn close_descriptors() -> std::io::Result<()> {
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn command_output(command: &mut Command, label: &str) -> Result<String> {
    let output = output(command, label)?;
    ensure!(
        output.status.success(),
        "{label} could not finish: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).context("The host returned unreadable text")
}

pub fn output(command: &mut Command, label: &str) -> Result<Output> {
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null());
    unsafe {
        command.pre_exec(close_descriptors);
    }
    command.output().with_context(|| label.to_owned())
}

/// Clear all three capability sets even if the parent supplied inheritable
/// capabilities. A UID change alone does not clear the inheritable set.
pub fn clear_capabilities() -> std::io::Result<()> {
    use rustix::thread::{CapabilitySet, CapabilitySets};
    rustix::thread::set_capabilities(
        None,
        CapabilitySets {
            effective: CapabilitySet::empty(),
            permitted: CapabilitySet::empty(),
            inheritable: CapabilitySet::empty(),
        },
    )?;
    Ok(())
}

/// Observe completion until the caller's original stop budget expires.
/// Tests provide observations and a manual clock; production keeps systemd's
/// asynchronous stop, so a slow stop is not reported as instant completion.
pub fn wait_for_stopped(
    unit: &str,
    mut state: impl FnMut() -> Result<String>,
    mut expired: impl FnMut() -> bool,
    mut pause: impl FnMut(),
) -> Result<()> {
    loop {
        let observation = state().unwrap_or_else(|_| "unanswered".to_owned());
        if matches!(observation.trim(), "inactive" | "failed") {
            return Ok(());
        }
        ensure!(!expired(), "SeedDesk's console login did not finish stopping: {unit}={observation}. Check its system journal before retrying.");
        pause();
    }
}

/// Let the console opener restore its pinned parallel login before ending an
/// orphan. Both waits share the caller's existing stop budget.
pub fn finish_console_stop(
    unit: &str,
    mut state: impl FnMut() -> Result<String>,
    mut natural_exit_expired: impl FnMut() -> bool,
    stop_expired: impl FnMut() -> bool,
    stop_orphan: impl FnOnce() -> Result<()>,
    mut pause: impl FnMut(),
) -> Result<()> {
    if wait_for_stopped(unit, &mut state, &mut natural_exit_expired, &mut pause).is_ok() {
        return Ok(());
    }
    stop_orphan()?;
    wait_for_stopped(unit, state, stop_expired, pause)
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;

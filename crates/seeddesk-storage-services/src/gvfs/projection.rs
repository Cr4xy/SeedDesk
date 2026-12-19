//! Reconcile native mount readiness with the independent FUSE exporter.
use super::*;
use std::{
    process::{Command as Process, Stdio},
    thread,
    time::Duration,
};
pub const ARGUMENT: &str = "--seeddesk-gvfs-probe";
pub fn confirm(
    shared: &Shared,
    host: &Arc<dyn Host>,
    handle: Handle,
    advertised: Option<PathBuf>,
    bridge: Bridge,
) -> Option<Event> {
    let watchdog = seeddesk_core::clock::Watchdog::named("gvfs.projection_ready");
    let deadline = watchdog.deadline(Duration::from_secs(10));
    loop {
        if !confirmation_current(shared, &handle, &bridge) {
            return None;
        }
        if let Some(event) = projection_event(
            handle.clone(),
            host.confirm_root(advertised.clone(), &bridge),
        ) {
            return Some(event);
        }
        if watchdog.expired(deadline) {
            return Some(Event::MountFailed {
                handle,
                retained: true,
                failure: Failure::new(
                    FailureKind::Busy,
                    "The shared folder has not become available. Disconnect and try again.",
                ),
            });
        }
        // sleep: exempt gvfsd-fuse exposes no POSIX export-ready event;
        // its mount tracker can lag the native GIO mount notification.
        #[allow(clippy::disallowed_methods)]
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
            Duration::from_millis(100).min(watchdog.remaining(deadline)),
        ));
    }
}

fn confirmation_current(shared: &Shared, handle: &Handle, bridge: &Bridge) -> bool {
    let model = shared.lock().unwrap();
    model
        .bridge
        .as_ref()
        .is_some_and(|b| b.identity == bridge.identity)
        && model
            .mounts
            .get(handle)
            .is_some_and(|m| m.native_exported && matches!(m.view.readiness, Readiness::Starting))
}
pub fn projection_event(handle: Handle, result: Result<Option<PathBuf>, Failure>) -> Option<Event> {
    match result {
        Ok(Some(root)) => Some(Event::RootConfirmed { handle, root }),
        Ok(None) => None,
        Err(failure) => Some(Event::MountFailed {
            handle,
            retained: true,
            failure,
        }),
    }
}
pub fn probe_directory(
    path: &std::path::Path,
    active: &Arc<std::sync::atomic::AtomicUsize>,
) -> Result<bool, Failure> {
    use std::sync::atomic::Ordering;
    if active.fetch_add(1, Ordering::AcqRel) >= 8 {
        active.fetch_sub(1, Ordering::AcqRel);
        return Err(busy());
    }
    let mut process = Process::new("/proc/self/exe");
    process
        .arg(ARGUMENT)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    use std::os::unix::process::CommandExt;
    let parent = std::process::id();
    // SAFETY: only async-signal-safe syscalls run after fork; the parent
    // check closes the death-before-prctl race for this disposable probe.
    unsafe {
        process.pre_exec(move || {
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::EPIPE));
            }
            Ok(())
        });
    }
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            active.fetch_sub(1, Ordering::AcqRel);
            return Err(io_failure(error));
        }
    };
    let bound = seeddesk_core::clock::Watchdog::named("gvfs.projection_probe")
        .within(Duration::from_secs(2));
    match seeddesk_wait::child_exit(&mut child, &bound) {
        Ok(Some(status)) => {
            active.fetch_sub(1, Ordering::AcqRel);
            Ok(status.success())
        }
        _ => {
            let _ = child.kill();
            let active = Arc::clone(active);
            // Keep ownership until even an uninterruptible kernel request ends.
            // Eight retained probes bound this path; no model mutex waits here.
            thread::spawn(move || {
                let _ = child.wait();
                active.fetch_sub(1, Ordering::AcqRel);
            });
            Err(Failure::new(
                FailureKind::Busy,
                "The shared folder check is still waiting for the device.",
            ))
        }
    }
}

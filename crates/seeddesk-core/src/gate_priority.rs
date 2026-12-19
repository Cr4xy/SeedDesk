//! Host scheduling policy for Mutator process trees.

use crate::{
    desktop_protocol::TRUSTED_CONTROLLER_PATH,
    resource_control::{
        background_work_control_group, background_work_is_available, BACKGROUND_WORK_CPU_IDLE,
        BACKGROUND_WORK_SOCKET_PATH,
    },
};
use std::{ffi::OsStr, fs, io, os::unix::process::CommandExt, path::Path, process::Command};

/// Minimum CPU niceness for Mutator workers: 10 lets interactive work (0) win CPU while allowing
/// progress; processes already at a higher niceness are never promoted back to 10.
pub const BACKGROUND_WORK_MINIMUM_NICE: i32 = 10;

/// Passed into background process trees so the VM harness can prove QEMU
/// stayed below the same scheduling boundary as the rest of the work.
pub const BACKGROUND_WORK_MINIMUM_NICE_ENV: &str = "SEEDDESK_BACKGROUND_WORK_MINIMUM_NICE";

/// Declares the aggregate CPU policy to descendants such as the VM harness,
/// which can independently verify the host process stayed inside the
/// package-owned background group.
pub const BACKGROUND_WORK_CPU_IDLE_ENV: &str = "SEEDDESK_BACKGROUND_WORK_CPU_IDLE";
pub const BACKGROUND_WORK_ALLOWED_CPUS_ENV: &str = "SEEDDESK_BACKGROUND_WORK_ALLOWED_CPUS";

/// Wrap program in the controller's privileged self-enrollment wrapper when advertised; enrollment
/// runs before Bubblewrap and execs into program so all descendants inherit one cgroup.
pub fn background_work_command(program: &Path) -> io::Result<Command> {
    let env_socket = std::env::var_os(crate::resource_control::BACKGROUND_WORK_SOCKET_ENV);
    let socket = match env_socket.as_deref() {
        Some(path) if path != OsStr::new(BACKGROUND_WORK_SOCKET_PATH) => env_socket,
        _ if background_work_is_available()? => {
            Some(std::ffi::OsString::from(BACKGROUND_WORK_SOCKET_PATH))
        }
        _ => None,
    };
    background_work_command_for(program, socket.as_deref())
}

fn background_work_command_for(
    program: &Path,
    background_work_socket: Option<&OsStr>,
) -> io::Result<Command> {
    if background_work_socket != Some(OsStr::new(BACKGROUND_WORK_SOCKET_PATH)) {
        return background_work_command_at(
            program,
            background_work_socket,
            Path::new(TRUSTED_CONTROLLER_PATH),
        );
    }
    #[cfg(test)]
    if let Some(command) = TEST_BACKGROUND_LAYOUT.with(|fixture| {
        fixture.borrow().as_ref().map(|layout| {
            background_work_command_for_layout(program, background_work_socket, layout)
        })
    }) {
        return command;
    }
    background_work_command_for_layout(
        program,
        background_work_socket,
        &crate::locations::RuntimeLocations::from_session_or_host().map_err(io::Error::other)?,
    )
}

#[cfg(test)]
thread_local! {
    static TEST_BACKGROUND_LAYOUT: std::cell::RefCell<Option<crate::locations::RuntimeLocations>> = const { std::cell::RefCell::new(None) };
}

/// Keep a command-construction fixture independent of the host's installation.
/// Verification still opens the fixture's real controller and parent tree.
#[cfg(test)]
pub(crate) fn with_test_background_layout<T>(
    layout: &crate::locations::RuntimeLocations,
    construct: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<crate::locations::RuntimeLocations>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_BACKGROUND_LAYOUT.with(|fixture| fixture.replace(self.0.take()));
        }
    }
    let _restore =
        Restore(TEST_BACKGROUND_LAYOUT.with(|fixture| fixture.replace(Some(layout.clone()))));
    construct()
}
fn background_work_command_for_layout(
    program: &Path,
    background_work_socket: Option<&OsStr>,
    layout: &crate::locations::RuntimeLocations,
) -> io::Result<Command> {
    if background_work_socket == Some(OsStr::new(BACKGROUND_WORK_SOCKET_PATH)) {
        let controller = layout.resolve(TRUSTED_CONTROLLER_PATH);
        crate::runtime_trust::verify_entry(
            layout,
            &controller,
            crate::runtime_trust::RuntimeEntry::Executable,
        )
        .map_err(io::Error::other)?;
        return background_work_command_at(program, background_work_socket, &controller);
    }
    background_work_command_at(
        program,
        background_work_socket,
        Path::new(TRUSTED_CONTROLLER_PATH),
    )
}

fn background_work_command_at(
    program: &Path,
    background_work_socket: Option<&OsStr>,
    controller: &Path,
) -> io::Result<Command> {
    match background_work_socket {
        None => Ok(Command::new(program)),
        Some(path) if path == OsStr::new(BACKGROUND_WORK_SOCKET_PATH) => {
            let mut command = Command::new(controller);
            command.arg("run-background").arg("--").arg(program);
            Ok(command)
        }
        Some(path) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} names unexpected endpoint {:?}",
                crate::resource_control::BACKGROUND_WORK_SOCKET_ENV,
                path
            ),
        )),
    }
}

/// Lower command priority before Mutator execution; adjusting the outer sandbox ensures all
/// descendants inherit it and an unprivileged cap-dropped sandbox cannot raise its priority back.
pub fn configure_background_work_priority(command: &mut Command) -> io::Result<()> {
    command.env(
        BACKGROUND_WORK_MINIMUM_NICE_ENV,
        BACKGROUND_WORK_MINIMUM_NICE.to_string(),
    );
    if background_work_is_available()? {
        command.env(
            crate::resource_control::BACKGROUND_WORK_SOCKET_ENV,
            BACKGROUND_WORK_SOCKET_PATH,
        );
        // Only declare the stronger CPU policy when the live cgroup proves it, preserving
        // compatibility with older brokers.
        if let Some(cpus) = active_background_cpu_list(&background_work_control_group())? {
            command
                .env(
                    BACKGROUND_WORK_CPU_IDLE_ENV,
                    BACKGROUND_WORK_CPU_IDLE.to_string(),
                )
                .env(BACKGROUND_WORK_ALLOWED_CPUS_ENV, cpus);
        }
    }
    lower_background_priority(command)
}

/// Use the declared reduced mode after enrollment failed. Withdraw aggregate
/// claims so descendants never report protection this process did not obtain.
pub fn configure_nice_only_priority(command: &mut Command) -> io::Result<()> {
    command
        .env(
            BACKGROUND_WORK_MINIMUM_NICE_ENV,
            BACKGROUND_WORK_MINIMUM_NICE.to_string(),
        )
        .env_remove(crate::resource_control::BACKGROUND_WORK_SOCKET_ENV)
        .env_remove(BACKGROUND_WORK_CPU_IDLE_ENV)
        .env_remove(BACKGROUND_WORK_ALLOWED_CPUS_ENV);
    lower_background_priority(command)
}

fn lower_background_priority(command: &mut Command) -> io::Result<()> {
    let inherited = current_process_niceness()?;
    if inherited >= BACKGROUND_WORK_MINIMUM_NICE {
        return Ok(());
    }

    // SAFETY: this closure runs after fork and before exec. `setpriority` is a
    // single Linux syscall, the successful path allocates nothing, and the
    // error construction is the operation Command::pre_exec explicitly
    // permits a closure to return.
    unsafe {
        command.pre_exec(|| {
            if libc::setpriority(libc::PRIO_PROCESS, 0, BACKGROUND_WORK_MINIMUM_NICE) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

fn active_background_cpu_list(group: &Path) -> io::Result<Option<String>> {
    let idle = match fs::read_to_string(group.join("cpu.idle")) {
        Ok(idle) => idle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if idle.trim().parse::<u8>().ok() != Some(BACKGROUND_WORK_CPU_IDLE) {
        return Ok(None);
    }
    let cpus = fs::read_to_string(group.join("cpuset.cpus.effective"))?;
    let cpus = cpus.trim();
    if cpus.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "background-work cgroup has an empty effective CPU set",
        ));
    }
    Ok(Some(cpus.to_owned()))
}

fn current_process_niceness() -> io::Result<i32> {
    // `getpriority` may successfully return -1, so errno has to distinguish
    // that value from an error. errno is thread-local; reading it here also
    // means the value belongs to the exact thread which will spawn the gate.
    let errno = unsafe { libc::__errno_location() };
    unsafe {
        *errno = 0;
    }
    let niceness = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    let error = unsafe { *errno };
    if niceness == -1 && error != 0 {
        Err(io::Error::from_raw_os_error(error))
    } else {
        Ok(niceness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn background_priority_reaches_children_and_new_sessions() {
        let inherited = current_process_niceness().unwrap();
        let expected = inherited.max(BACKGROUND_WORK_MINIMUM_NICE);
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "printf '%s\n' \"$(/usr/bin/nice)\"; /usr/bin/setsid /bin/sh -c /usr/bin/nice",
        ]);
        configure_background_work_priority(&mut command).unwrap();

        assert!(command.get_envs().any(|(name, value)| {
            name == OsStr::new(BACKGROUND_WORK_MINIMUM_NICE_ENV) && value == Some(OsStr::new("10"))
        }));
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let observed = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| line.trim().parse::<i32>().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(observed, vec![expected, expected]);
    }

    #[test]
    fn one_broker_wrapper_precedes_every_mutator_worker_descendant() {
        let command = background_work_command_at(
            Path::new("/usr/bin/bwrap"),
            Some(OsStr::new(BACKGROUND_WORK_SOCKET_PATH)),
            Path::new(TRUSTED_CONTROLLER_PATH),
        )
        .unwrap();
        assert_eq!(command.get_program(), OsStr::new(TRUSTED_CONTROLLER_PATH));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                OsStr::new("run-background"),
                OsStr::new("--"),
                OsStr::new("/usr/bin/bwrap")
            ]
        );
    }

    #[test]
    fn account_workers_verify_the_account_controller_and_keep_the_fixed_endpoint() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let uid = unsafe { libc::geteuid() };
        let layout = crate::locations::RuntimeLocations::test_account(uid, root.path());
        crate::runtime_installation::prepare_storage(&layout).unwrap();
        let controller = layout.resolve(TRUSTED_CONTROLLER_PATH);
        std::fs::create_dir_all(controller.parent().unwrap()).unwrap();
        for parent in [controller.parent().unwrap(), layout.private_root()] {
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        seeddesk_atomic_file::write(&controller, b"fixture").unwrap();
        std::fs::set_permissions(&controller, std::fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint = Some(OsStr::new(BACKGROUND_WORK_SOCKET_PATH));
        let command =
            background_work_command_for_layout(Path::new("/usr/bin/bwrap"), endpoint, &layout)
                .unwrap();
        assert_eq!(command.get_program(), controller.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["run-background", "--", "/usr/bin/bwrap"]
        );
        std::fs::set_permissions(&controller, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            background_work_command_for_layout(Path::new("/usr/bin/bwrap"), endpoint, &layout)
                .is_err()
        );
    }
    #[test]
    fn workers_without_an_enrollment_offer_still_lower_their_niceness() {
        let command = background_work_command_for(Path::new("/usr/bin/bwrap"), None).unwrap();
        assert_eq!(command.get_program(), OsStr::new("/usr/bin/bwrap"));
        assert_eq!(command.get_args().count(), 0);
    }

    #[test]
    fn an_unknown_resource_control_endpoint_is_never_silently_accepted() {
        assert!(background_work_command_for(
            Path::new("/usr/bin/bwrap"),
            Some(OsStr::new("/tmp/not-the-broker")),
        )
        .is_err());
    }

    #[test]
    fn only_a_live_idle_partition_is_declared_to_worker_descendants() {
        let temporary = tempfile::tempdir().unwrap();
        let group = temporary.path();
        seeddesk_atomic_file::write(group.join("cpu.idle"), "0\n").unwrap();
        assert_eq!(active_background_cpu_list(group).unwrap(), None);

        seeddesk_atomic_file::write(group.join("cpu.idle"), "1\n").unwrap();
        assert!(active_background_cpu_list(group).is_err());
        seeddesk_atomic_file::write(group.join("cpuset.cpus.effective"), "2-3,6-7\n").unwrap();
        assert_eq!(
            active_background_cpu_list(group).unwrap().as_deref(),
            Some("2-3,6-7")
        );
    }
}

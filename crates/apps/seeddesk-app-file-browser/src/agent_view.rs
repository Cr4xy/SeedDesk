//! The agent view: File Explorer started by the Mutator inside a chat's command sandbox,
//! showing what that chat's agent can see.
//!
//! Its window draws through a desktop connection the Mutator handed in, which the desktop
//! counts as the Mutator's. Whatever this window starts runs beside it in the same sandbox,
//! process namespace and user. A non-dumpable process refuses ptrace, pidfd_getfd,
//! process_vm_readv/writev and /proc/<pid>/mem to every process without CAP_SYS_PTRACE over
//! its user namespace, whatever kernel.yama.ptrace_scope says, and nothing in the sandbox
//! holds that. Programs this window starts become dumpable again through exec, which is
//! harmless: they inherit none of the window's descriptors. The window process itself must
//! never exec while it holds the connection, since exec makes it dumpable again, and must
//! never hand the connection to another process. File Explorer has one such exec,
//! `private_bus::enter`, which `main` and the window shell both call at start. It does nothing
//! here: the Mutator's session bus address is inherited, and without one the holder it looks for
//! would lie in `/tmp`, a fresh empty folder in this sandbox. Never place a holder there.

/// Set by the Mutator's chat host for the agent view
/// (`seeddesk-mutator-backend/src/workspace/browser.rs`); both names must stay the same.
pub const CHAT_ENVIRONMENT: &str = "SEEDDESK_AGENT_VIEW_CHAT";

/// Makes this process non-dumpable when `chat` is present (the value of
/// [`CHAT_ENVIRONMENT`]), and says whether it did. Any value counts, so a malformed one
/// still protects. Outside the agent view nothing changes: File Explorer keeps its core dumps.
pub fn protect(chat: Option<&std::ffi::OsStr>) -> std::io::Result<bool> {
    if chat.is_none() {
        return Ok(false);
    }
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::process::{
        dumpable_behavior, pidfd_getfd, pidfd_open, set_ptracer, DumpableBehavior, ForeignRawFd,
        PTracer, Pid, PidfdFlags, PidfdGetfdFlags,
    };
    use std::{
        ffi::OsStr,
        os::{fd::AsRawFd, unix::net::UnixStream},
        process::Command,
    };

    #[test]
    fn outside_the_agent_view_nothing_changes() {
        assert_eq!(dumpable_behavior().unwrap(), DumpableBehavior::Dumpable);
        assert!(!protect(None).unwrap());
        assert_eq!(dumpable_behavior().unwrap(), DumpableBehavior::Dumpable);
    }

    #[test]
    fn the_agent_view_makes_itself_non_dumpable() {
        const ROLE: &str = "SEEDDESK_TEST_AGENT_VIEW_DUMPABLE_ROLE";
        if std::env::var_os(ROLE).is_some() {
            assert!(protect(Some(OsStr::new("7"))).unwrap());
            assert_eq!(dumpable_behavior().unwrap(), DumpableBehavior::NotDumpable);
            return;
        }
        let name = std::thread::current().name().unwrap().to_owned();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &name, "--test-threads=1"])
            .env(ROLE, "child");
        let mut child = command.spawn().unwrap();
        let owned = crate::child::ReapChild(&mut child);
        assert!(owned.0.wait().unwrap().success());
    }

    #[test]
    fn a_program_the_agent_view_starts_cannot_take_its_connection() {
        const ROLE: &str = "SEEDDESK_TEST_AGENT_VIEW_CONNECTION_ROLE";
        const TARGET_PID: &str = "SEEDDESK_TEST_AGENT_VIEW_TARGET_PID";
        const TARGET_FD: &str = "SEEDDESK_TEST_AGENT_VIEW_TARGET_FD";
        match std::env::var(ROLE).ok().as_deref() {
            Some("program") => {
                let raw_pid: i32 = std::env::var(TARGET_PID).unwrap().parse().unwrap();
                let pid = Pid::from_raw(raw_pid).unwrap();
                let target_fd: ForeignRawFd = std::env::var(TARGET_FD).unwrap().parse().unwrap();
                let pidfd = pidfd_open(pid, PidfdFlags::empty()).unwrap();
                let error = pidfd_getfd(&pidfd, target_fd, PidfdGetfdFlags::empty()).unwrap_err();
                assert_eq!(error, rustix::io::Errno::PERM);
                return;
            }
            Some("window") => {
                assert!(protect(Some(OsStr::new("7"))).unwrap());
                // Lift Yama for this process so the test proves the non-dumpable
                // attribute alone refuses descriptor theft on every host.
                let _ = set_ptracer(PTracer::Any);
                let (connection, _peer) = UnixStream::pair().unwrap();
                let name = std::thread::current().name().unwrap().to_owned();
                let mut command = Command::new(std::env::current_exe().unwrap());
                command
                    .args(["--exact", &name, "--test-threads=1"])
                    .env(ROLE, "program")
                    .env(TARGET_PID, std::process::id().to_string())
                    .env(TARGET_FD, connection.as_raw_fd().to_string());
                let mut child = command.spawn().unwrap();
                let owned = crate::child::ReapChild(&mut child);
                assert!(owned.0.wait().unwrap().success());
                drop(connection);
                return;
            }
            Some(other) => panic!("unexpected test role: {other}"),
            None => {}
        }
        let name = std::thread::current().name().unwrap().to_owned();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &name, "--test-threads=1"])
            .env(ROLE, "window");
        let mut child = command.spawn().unwrap();
        let owned = crate::child::ReapChild(&mut child);
        assert!(owned.0.wait().unwrap().success());
    }
}

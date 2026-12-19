//! The hook that gives a started program the soft descriptor limit this
//! process was born with; [`seeddesk_wait::descriptor_limit`] records it when a
//! process raises its own limit.

use std::os::unix::process::CommandExt;
use std::process::Command;

pub use seeddesk_wait::descriptor_limit::{raise, raised, restore_original};

/// Do not use for user-chosen files: pre_exec forces execvp, and glibc execvp falls back to /bin/sh
/// on ENOEXEC.
pub fn for_child(command: &mut Command) -> &mut Command {
    // SAFETY: restore_original is async-signal-safe: an atomic load and the
    // getrlimit/setrlimit system calls, with no allocation or lock.
    unsafe {
        command.pre_exec(restore_original);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};

    fn soft() -> u64 {
        getrlimit(Resource::Nofile).current.unwrap_or(u64::MAX)
    }

    fn reported(command: &mut Command) -> u64 {
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        std::str::from_utf8(&output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn shell_soft_limit() -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "ulimit -Sn"]);
        command
    }

    /// Each test has a process of its own, so lowering and raising this
    /// process's limit is its own affair.
    #[test]
    fn a_started_program_gets_the_soft_limit_from_before_the_raise() {
        let limit = getrlimit(Resource::Nofile);
        let Some(hard) = limit.maximum.filter(|hard| *hard > 256) else {
            panic!("this test needs a hard descriptor limit above 256: {limit:?}");
        };
        let ordinary = 256;
        setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(ordinary),
                maximum: limit.maximum,
            },
        )
        .unwrap();
        // Prepared before the raise, started after it.
        let mut early = shell_soft_limit();
        for_child(&mut early);
        let raised = raise(1024).unwrap();
        assert_eq!(raised, hard.min(1024));
        assert_eq!(soft(), raised);
        assert_eq!(raise(512).unwrap(), raised, "a lower wish keeps the limit");
        assert_eq!(reported(&mut early), ordinary);
        assert_eq!(reported(for_child(&mut shell_soft_limit())), ordinary);
        assert_eq!(
            reported(&mut shell_soft_limit()),
            raised,
            "without the hook the child inherits the raised limit"
        );
        assert_eq!(soft(), raised, "the restore happens only in the child");
    }

    #[test]
    fn a_process_that_never_raised_hands_its_limit_on_unchanged() {
        let before = soft();
        assert_eq!(reported(for_child(&mut shell_soft_limit())), before);
    }
}

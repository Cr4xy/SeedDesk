//! What the launchers of gates and builds tell the scheduler's clients.
//!
//! A sandboxed gate or build sees the shared-state directory only through
//! what its launcher binds in, and cannot derive the directory from Git
//! storage it does not see, so its launcher names it
//! ([`SHARED_STATE_ENV`]). The rest is the person's CPU target as Mutator
//! Settings may hold it, and the background group a launcher may hand on.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// Set for the merge manager's validation, which the scheduler serves in the
/// merge manager's class, ahead of every ordinary chat
/// (`scripts/sdscheduler_client.py` reads it).
pub const GATE_LANDING_ENV: &str = "SEEDDESK_GATE_LANDING";
/// Names the shared-state directory (`<common>/seeddesk`) to a sandboxed gate
/// or build, whose mounts hide the Git storage it is otherwise derived from
/// (`SHARED_STATE_ENV` in `scripts/repository_state.py`).
pub const SHARED_STATE_ENV: &str = "SEEDDESK_SHARED_STATE";

pub const DEFAULT_TEST_WORKER_CPU_TARGET_PERCENT: u8 = 80;
/// The narrowest target that still lets work start on a host that is never
/// wholly idle, and the widest there is.
pub const MIN_TEST_WORKER_CPU_TARGET_PERCENT: u8 = 10;
pub const MAX_TEST_WORKER_CPU_TARGET_PERCENT: u8 = 100;
/// Names the writable bind-mounted background cgroup directory for a sandboxed gate or build whose
/// cgroup view is otherwise read-only. Set only while the stable controller delegates the group to
/// this user (`delegated_test_worker_group`).
pub const TEST_WORKER_CGROUP_ENV: &str = "SEEDDESK_TEST_WORKER_CGROUP";

/// The background group's directory, when the stable controller delegated it
/// to this user; `None` while it has not, which is not an error.
#[must_use]
pub fn delegated_test_worker_group() -> Option<PathBuf> {
    let group = seeddesk_core::resource_control::background_work_control_group();
    test_worker_group_is_delegated(&group).then_some(group)
}

/// Checks that `group` matches `delegate_background_work_group` delegation: user-owned real
/// directory and `cgroup.procs` with child memory accounting enabled. Required so each job can move
/// into its own child cgroup with readable memory usage.
#[must_use]
pub fn test_worker_group_is_delegated(group: &Path) -> bool {
    let user = unsafe { libc::geteuid() };
    let owned = |path: &Path, directory: bool| {
        fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.uid() == user
                && if directory {
                    metadata.is_dir()
                } else {
                    metadata.is_file()
                }
        })
    };
    if !owned(group, true) || !owned(&group.join("cgroup.procs"), false) {
        return false;
    }
    #[allow(clippy::disallowed_methods)]
    // host-open: a cgroup file: cgroupfs holds no pipe and no link
    let controllers = fs::read_to_string(group.join("cgroup.subtree_control"));
    controllers.is_ok_and(|controllers| {
        controllers
            .split_ascii_whitespace()
            .any(|controller| controller == "memory")
    })
}

#[must_use]
pub fn valid_test_worker_cpu_target(percent: u64) -> bool {
    (u64::from(MIN_TEST_WORKER_CPU_TARGET_PERCENT)..=u64::from(MAX_TEST_WORKER_CPU_TARGET_PERCENT))
        .contains(&percent)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn the_cpu_target_settings_may_hold_is_bounded() {
        for accepted in [10, 65, 80, 100] {
            assert!(valid_test_worker_cpu_target(accepted), "{accepted}");
        }
        for refused in [0, 5, 9, 101] {
            assert!(!valid_test_worker_cpu_target(refused), "{refused}");
        }
        assert!(valid_test_worker_cpu_target(u64::from(
            DEFAULT_TEST_WORKER_CPU_TARGET_PERCENT
        )));
    }

    /// The scheduler's clients read the group from this exact name.
    #[test]
    fn a_background_group_counts_as_delegated_only_as_the_controller_leaves_it() {
        assert_eq!(TEST_WORKER_CGROUP_ENV, "SEEDDESK_TEST_WORKER_CGROUP");
        let temporary = tempfile::tempdir().unwrap();
        let group = temporary.path().join("seeddesk-background-work.service");
        assert!(!test_worker_group_is_delegated(&group), "no group at all");
        fs::create_dir(&group).unwrap();
        seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "cpu memory\n").unwrap();
        assert!(
            !test_worker_group_is_delegated(&group),
            "a group whose members this user cannot move is not delegated"
        );
        seeddesk_atomic_file::write(group.join("cgroup.procs"), "").unwrap();
        assert!(test_worker_group_is_delegated(&group));
        seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "cpu io\n").unwrap();
        assert!(
            !test_worker_group_is_delegated(&group),
            "children without memory accounting say nothing of what a job used"
        );
        seeddesk_atomic_file::write(group.join("cgroup.subtree_control"), "memory\n").unwrap();
        let link = temporary.path().join("linked.service");
        std::os::unix::fs::symlink(&group, &link).unwrap();
        assert!(
            !test_worker_group_is_delegated(&link),
            "a link is never bound in place of the group"
        );
    }
}

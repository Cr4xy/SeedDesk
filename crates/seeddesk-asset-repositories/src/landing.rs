//! What a SeedDesk repository's merge manager keeps in the asset repositories'
//! clones while it integrates, lands and pushes their work, named once for
//! the manager and the Mutator.
//!
//! Every SeedDesk checkout of one person shares the same clones, and each
//! checkout has a merge manager of its own. So whatever one manager keeps in a
//! clone carries a key derived from the SeedDesk repository it serves — its
//! common Git directory — and two managers never meet at a reference, a hold
//! or a worktree:
//!
//! - its integration commit of the repository, at [`integration_reference`],
//!   which a chat merges in for "Merge integration in" and a conflict;
//! - every proposal commit it accepted there, rooted at
//!   [`proposal_reference`] until it is no longer needed;
//! - a [`HoldKind::Landing`](crate::holds::HoldKind::Landing) hold by
//!   [`landing_holder`] for as long as it has work there to land or push, so
//!   taking the repository off the list never deletes landed work the remote
//!   has not received.
//!
//! A landing moves the clone's checked-out branch under the clone's
//! maintenance lock, then pushes it to [`REMOTE`]; a push that fails is the
//! repository's [`PUSH_REPORT`] in the status, and nothing else.

use std::path::Path;

/// The remote every clone is made with, and the one a landing pushes to.
pub const REMOTE: &str = "origin";

/// The kind of the status report a push writes.
pub const PUSH_REPORT: &str = "push";

/// The key of the merge manager of the SeedDesk repository whose common Git
/// directory is `seeddesk_common_git_directory`: sixteen hexadecimal digits,
/// the same for every path that resolves to that directory.
pub fn manager_key(seeddesk_common_git_directory: &Path) -> String {
    let resolved = std::fs::canonicalize(seeddesk_common_git_directory)
        .unwrap_or_else(|_| seeddesk_common_git_directory.to_path_buf());
    // FNV-1a: stable across versions and machines, and nothing here needs
    // more than to keep two repositories of one person apart.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in resolved.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

pub fn integration_reference(key: &str) -> String {
    format!("refs/seeddesk/merge-manager/{key}/integration")
}

/// Where the manager keyed `key` roots the accepted proposal commit `oid` in
/// a clone.
pub fn proposal_reference(key: &str, oid: &str) -> String {
    format!("refs/seeddesk/merge-manager/{key}/proposals/{oid}")
}

pub fn proposal_reference_prefix(key: &str) -> String {
    format!("refs/seeddesk/merge-manager/{key}/proposals/")
}

pub fn landing_holder(key: &str) -> String {
    format!("merge-manager-{key}")
}

pub fn upstream_reference(branch: &str) -> String {
    format!("refs/remotes/{REMOTE}/{branch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_one_repository_however_its_path_is_spelled() {
        let home = tempfile::tempdir().unwrap();
        let common = home.path().join("SeedDesk/.git");
        std::fs::create_dir_all(&common).unwrap();
        let spelled_twice = home.path().join("SeedDesk/../SeedDesk/.git");
        let key = manager_key(&common);
        assert_eq!(key.len(), 16);
        assert!(key.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(manager_key(&spelled_twice), key);
        let other = home.path().join("Other/.git");
        std::fs::create_dir_all(&other).unwrap();
        assert_ne!(manager_key(&other), key);
    }

    #[test]
    fn every_name_carries_the_key() {
        assert_eq!(
            integration_reference("0123456789abcdef"),
            "refs/seeddesk/merge-manager/0123456789abcdef/integration"
        );
        assert!(proposal_reference("0123456789abcdef", &"a".repeat(40))
            .starts_with(&proposal_reference_prefix("0123456789abcdef")));
        assert_eq!(
            landing_holder("0123456789abcdef"),
            "merge-manager-0123456789abcdef"
        );
        assert!(crate::holds::valid_holder(&landing_holder(
            "0123456789abcdef"
        )));
        assert_eq!(upstream_reference("main"), "refs/remotes/origin/main");
    }
}

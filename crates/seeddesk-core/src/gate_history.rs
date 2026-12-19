//! What the two callers that launch authoritative gates — a Mutator chat's
//! build broker and the merge manager — tell each gate they start.
//!
//! An *authoritative gate environment* is one line of work that gates the same
//! change repeatedly: a Mutator chat, or the merge manager's current merge
//! attempt. A gate told which one it belongs to runs the Test Jobs that
//! environment failed last time first, where their dependencies allow, and
//! records the ones it fails itself. `scripts/gate_history.py` owns the
//! record; `scripts/test_job_gate.py` does the ordering.
//!
//! Neither name is a capability and neither changes what a gate accepts. A
//! run given no environment runs its pending jobs in their declared order.
//! Every gate follows the same failure rule, wherever it runs: at the first
//! failure it starts nothing further, and the jobs already running finish
//! and keep their proofs.
//!
//! The same launchers also name the shared proof store the gate reads and
//! writes, and what the gate hands over once it passed.

/// The record itself, beside the repository's other shared SeedDesk state and
/// named exactly as `scripts/gate_history.py` names it. The gate appends to it
/// from inside its sandbox, so whoever launches one binds this file in.
pub const RECORD_FILE_NAME: &str = "gate-failures.jsonl";

/// Where the gate is told to find the record, so no test process below it has
/// to work out where the shared state directory is.
pub const GATE_HISTORY_FILE_ENV: &str = "SEEDDESK_GATE_HISTORY_FILE";

pub const GATE_ENVIRONMENT_ENV: &str = "SEEDDESK_GATE_ENVIRONMENT";

/// Shared SeedDesk state dir holding SDScheduler's per-asset-commit build records
/// (repository-builds/, sdscheduler/src/proof_store.cpp); job, flake, and acceptance proofs live in
/// sdscheduler/proofs.txt and sdscheduler/proofs_flake.txt.
pub const PROOF_STORE_DIRECTORY_NAME: &str = "proofs";

/// Env var naming the bind-mounted proof store to a sandboxed gate; when unset, no job is treated
/// as proven and no proof is written. Test runners strip it from every test's environment.
pub const PROOF_STORE_ENV: &str = "SEEDDESK_PROOF_STORE";

/// Sibling dir of proofs holding reusable runtime component outputs keyed by job key
/// (scripts/component_store.py); these are cached outputs only, never proofs.
pub const COMPONENT_STORE_DIRECTORY_NAME: &str = "component-outputs";

/// Env var naming the bind-mounted runtime component store for build jobs; when unset, every
/// component builds and nothing is kept. Test runners strip it from every test's environment.
pub const COMPONENT_STORE_ENV: &str = "SEEDDESK_COMPONENT_STORE";

/// The non-authoritative tree-check memo cache directory below shared SeedDesk
/// state (`<common>/seeddesk/tree-check-cache/`). Kept separate from `proofs/`
/// so sandboxes never need write access to the authoritative proof store.
pub const TREE_CHECK_CACHE_DIRECTORY_NAME: &str = "tree-check-cache";

pub const TREE_CHECK_CACHE_ENV: &str = "SEEDDESK_TREE_CHECK_CACHE";

/// Hand-over target built after pending jobs pass (none, apps <id>..., or runtime, per
/// PreviewScope::hand_over / landing_hand_over), chosen by the launching broker or merge manager.
pub const GATE_HAND_OVER_ENV: &str = "SEEDDESK_GATE_HAND_OVER";

/// Space-separated asset-repo apps built alongside a runtime hand-over (REPOSITORY_APPS_ENVIRONMENT
/// in scripts/test_job_gate.py), cached in the component store; older gates ignore it.
pub const GATE_HAND_OVER_REPOSITORY_APPS_ENV: &str = "SEEDDESK_GATE_HAND_OVER_REPOSITORY_APPS";

/// The longest an environment name may be, matching the record's own rule.
const MAX_ENVIRONMENT_BYTES: usize = 80;

/// Returns whether value is accepted by scripts/gate_history.py; callers unable to form a valid
/// name must declare no environment rather than send one the gate silently ignores.
pub fn valid_environment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ENVIRONMENT_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// The environment of a Mutator chat's own authoritative gates.
pub fn chat_environment(chat_identity: &str) -> Option<String> {
    if chat_identity.is_empty() {
        return None;
    }
    let name = format!("chat-{chat_identity}");
    valid_environment(&name).then_some(name)
}

/// Environment for one merge attempt (gates between additions of new work to the integration
/// commit); candidate repairs keep the same identity so failure history carries forward.
pub fn merge_environment(attempt_identity: &str) -> Option<String> {
    // Empty identity returns None so legacy state never collides on a shared "merge-" record.
    if attempt_identity.is_empty() {
        return None;
    }
    let name = format!("merge-{attempt_identity}");
    valid_environment(&name).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_environment_names_its_chat() {
        let identity = "00000000000000000000000000000002";
        assert_eq!(
            chat_environment(identity).as_deref(),
            Some("chat-00000000000000000000000000000002")
        );
    }

    #[test]
    fn a_merge_environment_names_its_attempt() {
        assert_eq!(
            merge_environment("0a1b2c3d").as_deref(),
            Some("merge-0a1b2c3d")
        );
    }

    #[test]
    fn a_name_the_record_would_refuse_is_no_environment() {
        assert!(chat_environment("Has Capitals And Spaces").is_none());
        assert!(merge_environment(&"0".repeat(MAX_ENVIRONMENT_BYTES)).is_none());
        assert!(!valid_environment(""));
        assert!(!valid_environment("-leading-hyphen"));
        assert!(!valid_environment("has/slash"));
    }

    #[test]
    fn an_absent_identity_is_no_environment_rather_than_a_shared_one() {
        assert!(chat_environment("").is_none());
        assert!(merge_environment("").is_none());
    }

    #[test]
    fn the_gate_reads_the_launch_vocabulary_by_these_names() {
        // `scripts/gate_plan.py`, `scripts/component_store.py` and
        // `scripts/test-all.sh` read these exact names.
        assert_eq!(PROOF_STORE_ENV, "SEEDDESK_PROOF_STORE");
        assert_eq!(PROOF_STORE_DIRECTORY_NAME, "proofs");
        assert_eq!(COMPONENT_STORE_ENV, "SEEDDESK_COMPONENT_STORE");
        assert_eq!(COMPONENT_STORE_DIRECTORY_NAME, "component-outputs");
        assert_eq!(TREE_CHECK_CACHE_ENV, "SEEDDESK_TREE_CHECK_CACHE");
        assert_eq!(TREE_CHECK_CACHE_DIRECTORY_NAME, "tree-check-cache");
        assert_eq!(GATE_HAND_OVER_ENV, "SEEDDESK_GATE_HAND_OVER");
        assert_eq!(
            GATE_HAND_OVER_REPOSITORY_APPS_ENV,
            "SEEDDESK_GATE_HAND_OVER_REPOSITORY_APPS"
        );
    }
}

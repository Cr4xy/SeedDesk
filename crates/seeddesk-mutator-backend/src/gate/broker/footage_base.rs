//! `make footage-base [COMMIT=<canonical commit>]`: where a chat without a
//! SeedDesk worktree records.
//!
//! Such a chat's diagnostics run in its gate checkout, which its first one
//! makes at canonical's tip and only a gate of its own moves afterwards. A
//! chat that never gates would stay on the SeedDesk it started with, sharing
//! no build with chats started later and showing another SeedDesk than they
//! do. This moves that checkout to canonical's tip, or to the commit several
//! chats agreed on.
//!
//! It is a focused command line the broker reads before it prepares the
//! attempt: the checkout moves while the attempt holds the chat's one place
//! for a gate or diagnostic, so neither runs meanwhile, and the sandbox then
//! only says where the checkout stands (`operation::FOCUSED_COMMAND_ROUTER`).

use super::operation::has_gated_checkout;
use super::state::BrokerBuildState;
use crate::gate::protocol::BuildRequestKind;
use crate::ChatWorkspace;
use anyhow::{bail, ensure, Context, Result};
use std::sync::{Arc, Mutex};

const LINE: &str = "make footage-base";
const LINE_WITH_COMMIT: &str = "make footage-base COMMIT=";

/// What a focused command line asks of the gate checkout: `None` when it asks
/// nothing, else the commit it names, canonical's tip without one.
pub fn requested(line: &str) -> Result<Option<Option<&str>>> {
    if line == LINE {
        return Ok(Some(None));
    }
    let Some(commit) = line.strip_prefix(LINE_WITH_COMMIT) else {
        return Ok(None);
    };
    ensure!(
        (7..=40).contains(&commit.len())
            && commit
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "make footage-base takes COMMIT=<canonical commit>, 7 to 40 hexadecimal digits"
    );
    Ok(Some(Some(commit)))
}

/// Move this chat's gate checkout to `commit`, canonical's tip without one.
/// Refused while it carries work the chat's gate accepted, whose offer names
/// the commit the checkout stands on.
pub fn set(
    workspace: &ChatWorkspace,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    commit: Option<&str>,
) -> Result<ChatWorkspace> {
    ensure!(
        !workspace.has_worktree(),
        "This chat records from its own SeedDesk worktree. Merge canonical there instead."
    );
    ensure!(
        has_gated_checkout(workspace, BuildRequestKind::FocusedCommand),
        "{}",
        crate::NO_WORKTREE_SENTENCE
    );
    let accepted = build_state
        .lock()
        .map_err(|_| anyhow::anyhow!("Mutator build attestation lock was poisoned"))?
        .attestation
        .is_some();
    ensure!(
        !accepted,
        "This chat's gate accepted work on the SeedDesk commit its checkout stands on, so make \
         footage-base does not move it. make check moves it to canonical's newest commit."
    );
    let canonical =
        crate::resolve_merge_source(crate::MergeSource::Canonical, &workspace.canonical_root)?;
    let commit = match commit {
        None => canonical,
        Some(named) => {
            let Some(commit) = crate::existing_commit(&workspace.canonical_root, named)? else {
                bail!("COMMIT={named} names no commit of SeedDesk");
            };
            ensure!(
                crate::checkout_git_status(
                    &workspace.canonical_root,
                    &["merge-base", "--is-ancestor", &commit, &canonical],
                    "look for the named commit in canonical's history",
                )?,
                "COMMIT={named} is no commit of canonical's history"
            );
            commit
        }
    };
    workspace
        .prepare_gate_checkout(&commit)
        .context("check the recording's SeedDesk commit out")
}

#[cfg(test)]
mod tests {
    use super::requested;

    #[test]
    fn only_its_own_exact_line_moves_the_checkout() {
        assert_eq!(requested("make footage-base").unwrap(), Some(None));
        assert_eq!(
            requested("make footage-base COMMIT=0123abc").unwrap(),
            Some(Some("0123abc"))
        );
        for other in [
            "make footage",
            "make footage-base-x",
            "make footage-base; id",
            " make footage-base",
        ] {
            assert_eq!(requested(other).unwrap(), None, "{other}");
        }
        for refused in [
            "make footage-base COMMIT=",
            "make footage-base COMMIT=main",
            "make footage-base COMMIT=0123abc; id",
            "make footage-base COMMIT=0123456789012345678901234567890123456789a",
        ] {
            assert!(requested(refused).is_err(), "{refused}");
        }
    }
}

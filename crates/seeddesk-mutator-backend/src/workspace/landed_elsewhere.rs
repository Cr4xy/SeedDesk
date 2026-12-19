//! Whether a chat's own work reached canonical through another chat's landing.
//!
//! A chat's committed work ordinarily reaches canonical as a proposal of its
//! own, and the merge manager's record of that landing is what writes the
//! chat's durable merged marker and puts Canon on its row. Another chat can
//! carry the same work there first: it takes a repair this chat owns, as
//! "Fix a flaky test the moment you meet one" in `docs/agents/flakes.md` tells it to, or
//! merges this chat's branch, and that chat's proposal lands. This chat then
//! takes canonical in, its range empties, and nothing of it is ever proposed,
//! so without this answer its row never says that its work landed.

use anyhow::Result;
use std::{
    collections::{BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::Mutex,
};

use super::assessment::{HotReloadEligibility, WorkspaceAssessment};
use super::command::stdin_line_batches;
use super::git::{
    checkout_git_stdout, checkout_git_streaming_stdout, checkout_git_streaming_stdout_with_input,
    existing_commit, nul_paths, reference_merge_base,
};
use super::merge::{resolve_merge_source, MergeSource};
use super::model::ChatWorkspace;

/// How many worktree revisions [`OwnWorkAnswers`] remembers. A process
/// inspects one chat, or a window's handful, so this only has to outlast the
/// revisions that are being looked at again.
const REMEMBERED_OWN_WORK_ANSWERS: usize = 32;

impl ChatWorkspace {
    /// Returns the canonical `HEAD` holding all of this chat's work if it landed without its own
    /// landing; requires an empty diff against canonical `HEAD` (not just an empty range, which
    /// unlanded integration satisfies, nor a child's parent branch), own reflog commits still
    /// differing from base (excluding reverts), and caches the own-work check per revision.
    pub fn own_work_on_canonical(
        &self,
        assessment: &WorkspaceAssessment,
    ) -> Result<Option<String>> {
        let head = assessment.head_oid.as_str();
        if !self.has_worktree()
            || assessment.uncommitted()
            || assessment.eligibility != HotReloadEligibility::NoChanges
            || crate::git_object_id(head).is_none()
            || head == self.base_oid
        {
            return Ok(None);
        }
        if !own_work_answers().answer(&self.path, head, || self.holds_own_work(head))? {
            return Ok(None);
        }
        let canonical = resolve_merge_source(MergeSource::Canonical, &self.canonical_root)?;
        let Some(met) = reference_merge_base(&self.canonical_root, &canonical, head)? else {
            return Ok(None);
        };
        Ok(same_tree(&self.canonical_root, head, &met)?.then_some(met))
    }

    fn holds_own_work(&self, head: &str) -> Result<bool> {
        if existing_commit(&self.canonical_root, &self.base_oid)?.is_none() {
            return Ok(false);
        }
        let since_start = checkout_git_streaming_stdout(
            &self.canonical_root,
            &[
                "diff",
                "--no-renames",
                "--name-only",
                "-z",
                &self.base_oid,
                head,
                "--",
            ],
            "list what changed since this chat began",
        )?;
        let changed_since_start: BTreeSet<&str> = nul_paths(&since_start).collect();
        if changed_since_start.is_empty() {
            return Ok(false);
        }
        let own = self.own_commits_in_history(head)?;
        if own.is_empty() {
            return Ok(false);
        }
        for (_, input) in stdin_line_batches(&own)? {
            let paths = checkout_git_streaming_stdout_with_input(
                &self.canonical_root,
                &[
                    "diff-tree",
                    "--no-commit-id",
                    "--no-renames",
                    "--name-only",
                    "-r",
                    "-z",
                    "--stdin",
                ],
                input.as_bytes(),
                "list what this chat's own commits changed",
            )?;
            if nul_paths(&paths).any(|path| changed_since_start.contains(path)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Returns single-parent reflog commits made on this branch still reachable from `head`; runs
    /// in the agent-unwritable canonical checkout since it only reads commits.
    fn own_commits_in_history(&self, head: &str) -> Result<Vec<String>> {
        let reference = format!("refs/heads/{}", self.branch);
        let reflog = checkout_git_streaming_stdout(
            &self.canonical_root,
            &["reflog", "show", "--format=%H%x09%gs", &reference, "--"],
            "read how this chat's branch moved",
        )?;
        let candidates: BTreeSet<String> = commits_made_on_branch(&reflog).into_iter().collect();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let reachable = checkout_git_streaming_stdout(
            &self.canonical_root,
            &["rev-list", "--no-merges", "--min-parents=1", head],
            "list the non-merge commits this chat still holds",
        )?;
        Ok(reachable
            .lines()
            .filter(|oid| candidates.contains(*oid))
            .map(ToOwned::to_owned)
            .collect())
    }
}

/// Parses `%H<TAB>%gs` reflog lines for commits made on the branch (`commit`, `commit (amend)`,
/// `commit (initial)`, `cherry-pick`, `revert`, newest first); intentionally ignores merges,
/// resets, fast-forwards, and rebased replays rather than guessing.
pub fn commits_made_on_branch(reflog: &str) -> Vec<String> {
    const MADE: [&str; 5] = [
        "commit",
        "commit (amend)",
        "commit (initial)",
        "cherry-pick",
        "revert",
    ];
    reflog
        .lines()
        .filter_map(|line| {
            let (commit, message) = line.split_once('\t')?;
            let made = MADE.iter().any(|action| {
                message
                    .strip_prefix(action)
                    .is_some_and(|rest| rest.starts_with(": "))
            });
            (made && crate::git_object_id(commit).is_some()).then(|| commit.to_owned())
        })
        .collect()
}

fn same_tree(repository: &Path, one: &str, other: &str) -> Result<bool> {
    let trees = checkout_git_stdout(
        repository,
        &[
            "rev-parse",
            &format!("{one}^{{tree}}"),
            &format!("{other}^{{tree}}"),
        ],
        "compare this chat's tree with canonical's",
    )?;
    let mut trees = trees.split_whitespace();
    Ok(matches!((trees.next(), trees.next()), (Some(one), Some(other)) if one == other))
}

/// Caches `(worktree, revision)` own-work results—valid across canonical moves since reflog and
/// `base_oid` don't change—and never caches failures.
struct OwnWorkAnswers {
    answers: Mutex<VecDeque<(PathBuf, String, bool)>>,
}

impl OwnWorkAnswers {
    const fn new() -> Self {
        Self {
            answers: Mutex::new(VecDeque::new()),
        }
    }

    fn answer(
        &self,
        worktree: &Path,
        head: &str,
        measure: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        if let Ok(answers) = self.answers.lock() {
            if let Some((_, _, holds)) = answers
                .iter()
                .find(|(path, oid, _)| path == worktree && oid == head)
            {
                return Ok(*holds);
            }
        }
        let holds = measure()?;
        if let Ok(mut answers) = self.answers.lock() {
            if answers.len() == REMEMBERED_OWN_WORK_ANSWERS {
                answers.pop_front();
            }
            answers.push_back((worktree.to_path_buf(), head.to_owned(), holds));
        }
        Ok(holds)
    }
}

fn own_work_answers() -> &'static OwnWorkAnswers {
    static ANSWERS: OwnWorkAnswers = OwnWorkAnswers::new();
    &ANSWERS
}
